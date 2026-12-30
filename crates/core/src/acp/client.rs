use std::collections::{HashMap, VecDeque};
use std::ffi::OsStr;
use std::fmt;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use crate::acp::wire::{
    RpcIncoming, RpcNotification, RpcOutgoingResponse, RpcRequest, parse_rpc_line,
};
use crate::models::CoreError;

const STDERR_RING_CAPACITY: usize = 4096;
const CALL_CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(50);
const ACP_READER_JOIN_TIMEOUT: Duration = Duration::from_secs(2);
const ACP_READER_JOIN_POLL_INTERVAL: Duration = Duration::from_millis(10);
const DEFAULT_FALLBACK_AGY_PATHS: [&str; 2] = ["/opt/homebrew/bin/agy", "/usr/local/bin/agy"];

/// Bidirectional stdio transport and shutdown hook for an ACP subprocess.
pub struct AcpTransport {
    pub stdin: Box<dyn Write + Send>,
    pub stdout: Box<dyn Read + Send>,
    pub stderr: Option<Box<dyn Read + Send>>,
    pub pid: Option<u32>,
    pub shutdown: Box<dyn FnOnce() + Send>,
}

impl fmt::Debug for AcpTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcpTransport")
            .field("has_stderr", &self.stderr.is_some())
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

/// Abstraction for starting an `agy acp` subprocess (injectable for in-memory tests).
pub trait AcpStarter: Send + Sync {
    fn start(&self, binary: &str, args: &[String]) -> Result<AcpTransport, CoreError>;

    /// Starts the subprocess with extra environment variables. Starters that do
    /// not need env support keep the default delegation to [`Self::start`].
    fn start_with_env(
        &self,
        binary: &str,
        args: &[String],
        env: &[(String, String)],
    ) -> Result<AcpTransport, CoreError> {
        let _ = env;
        self.start(binary, args)
    }
}

/// Production [`AcpStarter`] backed by `std::process::Command`.
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultAcpStarter;

impl AcpStarter for DefaultAcpStarter {
    fn start(&self, binary: &str, args: &[String]) -> Result<AcpTransport, CoreError> {
        self.start_with_env(binary, args, &[])
    }

    fn start_with_env(
        &self,
        binary: &str,
        args: &[String],
        env: &[(String, String)],
    ) -> Result<AcpTransport, CoreError> {
        let mut command = Command::new(binary);
        command.args(args);
        for (key, value) in env {
            command.env(key, value);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| CoreError::Acp(format!("failed to start `{binary}`: {err}")))?;

        let Some(stdin) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(CoreError::Acp(format!(
                "missing piped stdin for `{binary}`"
            )));
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(CoreError::Acp(format!(
                "missing piped stdout for `{binary}`"
            )));
        };
        let stderr = child
            .stderr
            .take()
            .map(|r| Box::new(r) as Box<dyn Read + Send>);
        let pid = Some(child.id());

        Ok(AcpTransport {
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
            stderr,
            pid,
            shutdown: Box::new(move || {
                let _ = child.kill();
                let _ = child.wait();
            }),
        })
    }
}

/// Builds the CLI arguments for `agy acp` matching `agent-manager`'s `acp.go`.
pub fn build_acp_args(app_data_dir: &str, disable_sandbox: bool) -> Vec<String> {
    let trimmed = app_data_dir.trim();
    let effective_dir = if trimmed.is_empty() {
        "antigravity"
    } else {
        trimmed
    };
    let mut args = vec![
        "acp".to_string(),
        "--app-data-dir".to_string(),
        effective_dir.to_string(),
        "--process-per-session".to_string(),
    ];
    if !disable_sandbox {
        args.push("--sandbox".to_string());
    }
    args.push("--stdio".to_string());
    args
}

/// Resolves the `agy` binary in order: `$HOME/.local/bin/agy`, `PATH`, `/opt/homebrew/bin/agy`, `/usr/local/bin/agy`.
pub fn resolve_agy_binary(home_dir: Option<&Path>, path_env: Option<&OsStr>) -> Option<PathBuf> {
    let fallbacks = [
        Path::new(DEFAULT_FALLBACK_AGY_PATHS[0]),
        Path::new(DEFAULT_FALLBACK_AGY_PATHS[1]),
    ];
    resolve_agy_binary_with_fallbacks(home_dir, path_env, &fallbacks)
}

fn resolve_agy_binary_with_fallbacks(
    home_dir: Option<&Path>,
    path_env: Option<&OsStr>,
    fallback_paths: &[&Path],
) -> Option<PathBuf> {
    if let Some(home) = home_dir
        && !home.as_os_str().is_empty()
    {
        let candidate = home.join(".local/bin/agy");
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }

    if let Some(paths) = path_env {
        for dir in std::env::split_paths(paths) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            let candidate = dir.join("agy");
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }

    for &candidate in fallback_paths {
        if is_executable_file(candidate) {
            return Some(candidate.to_path_buf());
        }
    }

    None
}

/// Resolves the `cline` binary in order: `$HOME/.local/bin/cline`, `PATH`,
/// `/opt/homebrew/bin/cline`, `/usr/local/bin/cline`.
pub fn resolve_cline_binary(home_dir: Option<&Path>, path_env: Option<&OsStr>) -> Option<PathBuf> {
    let fallbacks = [
        Path::new("/opt/homebrew/bin/cline"),
        Path::new("/usr/local/bin/cline"),
    ];
    if let Some(home) = home_dir
        && !home.as_os_str().is_empty()
    {
        let candidate = home.join(".local/bin/cline");
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    if let Some(paths) = path_env {
        for dir in std::env::split_paths(paths) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            let candidate = dir.join("cline");
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    for &candidate in &fallbacks {
        if is_executable_file(candidate) {
            return Some(candidate.to_path_buf());
        }
    }
    None
}

const FALLBACK_BIN_DIRS: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];

pub(crate) fn resolve_named_binaries(
    home_dir: Option<&Path>,
    path_env: Option<&OsStr>,
    names: &[&str],
) -> Option<PathBuf> {
    for name in names {
        if let Some(home) = home_dir
            && !home.as_os_str().is_empty()
        {
            let candidate = home.join(".local/bin").join(name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
        if let Some(paths) = path_env {
            for dir in std::env::split_paths(paths) {
                if dir.as_os_str().is_empty() {
                    continue;
                }
                let candidate = dir.join(name);
                if is_executable_file(&candidate) {
                    return Some(candidate);
                }
            }
        }
        for dir in FALLBACK_BIN_DIRS {
            let candidate = Path::new(dir).join(name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// Resolves the Grok Build (Cursor) binary: `grok` then `cursor-agent` across
/// `~/.local/bin`, `PATH`, `/opt/homebrew/bin`, `/usr/local/bin`. The generic
/// `agent` binary name is never accepted.
pub fn resolve_cursor_binary(home_dir: Option<&Path>, path_env: Option<&OsStr>) -> Option<PathBuf> {
    resolve_named_binaries(home_dir, path_env, &["grok", "cursor-agent"])
}

/// Resolves the Devin CLI binary `devin` across `~/.local/bin`, `PATH`,
/// `/opt/homebrew/bin`, `/usr/local/bin`.
pub fn resolve_devin_binary(home_dir: Option<&Path>, path_env: Option<&OsStr>) -> Option<PathBuf> {
    resolve_named_binaries(home_dir, path_env, &["devin"])
}

/// Resolves the OpenCode CLI binary `opencode` across `~/.local/bin`, `PATH`,
/// `/opt/homebrew/bin`, `/usr/local/bin`.
pub fn resolve_opencode_binary(
    home_dir: Option<&Path>,
    path_env: Option<&OsStr>,
) -> Option<PathBuf> {
    resolve_named_binaries(home_dir, path_env, &["opencode"])
}

/// Builds the ACP subprocess arguments for Grok Build (`grok agent stdio`) or
/// legacy Cursor CLI (`cursor-agent acp`).
pub fn build_cursor_acp_args(binary_path: &Path) -> Vec<String> {
    let base = binary_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match base.as_str() {
        "grok" | "grok.exe" | "grok.cmd" | "grok.bat" => {
            vec!["agent".to_string(), "stdio".to_string()]
        }
        _ => vec!["acp".to_string()],
    }
}

/// Builds the ACP subprocess arguments for Devin CLI.
pub fn build_devin_acp_args() -> Vec<String> {
    vec![
        "acp".to_string(),
        "--process-model".to_string(),
        "in-process".to_string(),
    ]
}

/// Builds the ACP subprocess arguments for OpenCode CLI.
pub fn build_opencode_acp_args() -> Vec<String> {
    vec!["acp".to_string()]
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

struct PendingState {
    closed: bool,
    close_reason: Option<String>,
    next_id: u64,
    pending_calls: HashMap<String, mpsc::Sender<Result<Value, CoreError>>>,
}

struct AcpProcessInner {
    pid: Option<u32>,
    closed_flag: AtomicBool,
    exit_notified: AtomicBool,
    state: Mutex<PendingState>,
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    shutdown: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    stderr_ring: Mutex<VecDeque<u8>>,
    stderr_thread: Mutex<Option<JoinHandle<()>>>,
    reader_thread: Mutex<Option<JoinHandle<()>>>,
}

impl AcpProcessInner {
    fn is_closed(&self) -> bool {
        self.closed_flag.load(Ordering::Acquire)
    }

    fn closed_error_message(&self) -> String {
        let stored = {
            let guard = lock_unpoisoned(&self.state);
            guard.close_reason.clone()
        };
        if let Some(reason) = stored {
            return reason;
        }
        let tail = format_stderr_tail(&self.stderr_ring);
        if tail.is_empty() {
            "acp process closed".to_string()
        } else {
            format!("acp process closed (stderr: {tail})")
        }
    }

    fn mark_closed_and_drain(&self, reason: &str) {
        self.closed_flag.store(true, Ordering::Release);
        let pending = {
            let mut guard = lock_unpoisoned(&self.state);
            if guard.closed {
                HashMap::new()
            } else {
                guard.closed = true;
                guard.close_reason = Some(reason.to_string());
                std::mem::take(&mut guard.pending_calls)
            }
        };
        for (_, tx) in pending {
            let _ = tx.send(Err(CoreError::Acp(reason.to_string())));
        }
    }

    fn close_writer(&self) {
        let writer = {
            let mut guard = lock_unpoisoned(&self.writer);
            guard.take()
        };
        drop(writer);
    }

    fn try_close_writer(&self) -> bool {
        let writer = match self.writer.try_lock() {
            Ok(mut guard) => guard.take(),
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner().take(),
            Err(TryLockError::WouldBlock) => return false,
        };
        drop(writer);
        true
    }

    fn close_writer_and_shutdown(&self) {
        if self.try_close_writer() {
            self.run_shutdown();
        } else {
            self.run_shutdown();
            self.close_writer();
        }
    }

    fn run_shutdown(&self) {
        let shutdown = {
            let mut guard = lock_unpoisoned(&self.shutdown);
            guard.take()
        };
        if let Some(cb) = shutdown {
            cb();
        }
    }

    fn join_stderr_if_not_current(&self) {
        join_handle_if_not_current(&self.stderr_thread);
    }

    fn join_reader_if_not_current(&self) {
        join_handle_if_not_current(&self.reader_thread);
    }

    fn deliver_response(&self, id: &Value, outcome: Result<Value, CoreError>) {
        let Some(id_key) = rpc_id_key(id) else {
            return;
        };
        let tx = {
            let mut guard = lock_unpoisoned(&self.state);
            guard.pending_calls.remove(&id_key)
        };
        if let Some(tx) = tx {
            let _ = tx.send(outcome);
        }
    }
}

struct PendingCallGuard<'a> {
    inner: &'a AcpProcessInner,
    id_key: String,
    armed: bool,
}

impl<'a> PendingCallGuard<'a> {
    fn new(inner: &'a AcpProcessInner, id_key: String) -> Self {
        Self {
            inner,
            id_key,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingCallGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let mut guard = lock_unpoisoned(&self.inner.state);
            guard.pending_calls.remove(&self.id_key);
        }
    }
}

/// Active JSON-RPC 2.0 stdio client session over an [`AcpTransport`].
pub struct AcpProcess {
    inner: Arc<AcpProcessInner>,
}

impl fmt::Debug for AcpProcess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcpProcess")
            .field("closed", &self.is_closed())
            .finish_non_exhaustive()
    }
}

impl AcpProcess {
    /// Spawns background stdout/stderr reader threads for `transport`.
    pub fn spawn(
        transport: AcpTransport,
        on_request: Arc<dyn Fn(Value, String, Value) + Send + Sync>,
        on_notification: Arc<dyn Fn(String, Value) + Send + Sync>,
        on_exit: Arc<dyn Fn(String) + Send + Sync>,
    ) -> Self {
        let inner = Arc::new(AcpProcessInner {
            pid: transport.pid,
            closed_flag: AtomicBool::new(false),
            exit_notified: AtomicBool::new(false),
            state: Mutex::new(PendingState {
                closed: false,
                close_reason: None,
                next_id: 1,
                pending_calls: HashMap::new(),
            }),
            writer: Mutex::new(Some(transport.stdin)),
            shutdown: Mutex::new(Some(transport.shutdown)),
            stderr_ring: Mutex::new(VecDeque::with_capacity(STDERR_RING_CAPACITY)),
            stderr_thread: Mutex::new(None),
            reader_thread: Mutex::new(None),
        });

        if let Some(stderr_reader) = transport.stderr {
            let inner_stderr = Arc::clone(&inner);
            match thread::Builder::new()
                .name("acp-stderr-reader".to_string())
                .spawn(move || read_stderr_loop(stderr_reader, &inner_stderr.stderr_ring))
            {
                Ok(handle) => {
                    let mut guard = lock_unpoisoned(&inner.stderr_thread);
                    *guard = Some(handle);
                }
                Err(err) => {
                    let msg = format!("failed to spawn acp stderr reader: {err}");
                    push_stderr_bytes(&inner.stderr_ring, msg.as_bytes());
                }
            }
        }

        let inner_reader = Arc::clone(&inner);
        let stdout = transport.stdout;
        let on_exit_fallback = Arc::clone(&on_exit);
        match thread::Builder::new()
            .name("acp-stdout-reader".to_string())
            .spawn(move || {
                let read_err =
                    run_stdout_loop(stdout, &inner_reader, &on_request, &on_notification);
                inner_reader.close_writer_and_shutdown();
                inner_reader.join_stderr_if_not_current();

                let tail = format_stderr_tail(&inner_reader.stderr_ring);
                let base = match read_err {
                    Some(err) => format!("acp stdout read error: {err}"),
                    None => "acp process exited (EOF)".to_string(),
                };
                let exit_reason = if tail.is_empty() {
                    base
                } else {
                    format!("{base} (stderr: {tail})")
                };
                inner_reader.mark_closed_and_drain(&exit_reason);

                if !inner_reader.exit_notified.swap(true, Ordering::AcqRel) {
                    on_exit(exit_reason);
                }
            }) {
            Ok(handle) => {
                let mut guard = lock_unpoisoned(&inner.reader_thread);
                *guard = Some(handle);
            }
            Err(err) => {
                let reason = format!("failed to spawn acp stdout reader: {err}");
                inner.close_writer_and_shutdown();
                inner.join_stderr_if_not_current();
                inner.mark_closed_and_drain(&reason);
                if !inner.exit_notified.swap(true, Ordering::AcqRel) {
                    on_exit_fallback(reason);
                }
            }
        }

        Self { inner }
    }

    /// Sends a JSON-RPC request and waits for its response while polling `cancel_flag`.
    pub fn call_with_cancel(
        &self,
        method: &str,
        params: Value,
        cancel_flag: &AtomicBool,
        timeout: Duration,
    ) -> Result<Value, CoreError> {
        if cancel_flag.load(Ordering::Acquire) {
            return Err(CoreError::Acp(format!("acp `{method}` cancelled")));
        }

        let (tx, rx) = mpsc::channel();
        let (id, id_key) = {
            let mut guard = lock_unpoisoned(&self.inner.state);
            if guard.closed {
                let reason = guard
                    .close_reason
                    .clone()
                    .unwrap_or_else(|| "acp process closed".to_string());
                return Err(CoreError::Acp(reason));
            }
            let id = guard.next_id;
            guard.next_id = guard.next_id.saturating_add(1);
            let id_key = id.to_string();
            guard.pending_calls.insert(id_key.clone(), tx);
            (id, id_key)
        };

        let mut pending_guard = PendingCallGuard::new(&self.inner, id_key);
        let req = RpcRequest::new(id, method, params);
        self.write_json(&req)?;

        let deadline = Instant::now().checked_add(timeout);
        loop {
            if cancel_flag.load(Ordering::Acquire) {
                return Err(CoreError::Acp(format!("acp `{method}` cancelled")));
            }
            let wait_slice = match deadline {
                Some(dl) => {
                    let now = Instant::now();
                    if now >= dl {
                        return Err(CoreError::Acp(format!(
                            "acp `{method}` timed out after {}ms",
                            timeout.as_millis()
                        )));
                    }
                    (dl - now).min(CALL_CANCEL_POLL_INTERVAL)
                }
                None => CALL_CANCEL_POLL_INTERVAL,
            };

            match rx.recv_timeout(wait_slice) {
                Ok(outcome) => {
                    pending_guard.disarm();
                    return outcome;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(CoreError::Acp(self.inner.closed_error_message()));
                }
            }
        }
    }

    /// Sends a JSON-RPC notification (no `id`).
    pub fn notify(&self, method: &str, params: Value) -> Result<(), CoreError> {
        self.write_json(&RpcNotification::new(method, params))
    }

    /// Sends a successful JSON-RPC response to a server-initiated request.
    pub fn respond_result(&self, id: Value, result: Value) -> Result<(), CoreError> {
        self.write_json(&RpcOutgoingResponse::ok(id, result))
    }

    /// Sends an error JSON-RPC response to a server-initiated request.
    pub fn respond_error(
        &self,
        id: Value,
        code: i64,
        message: impl Into<String>,
    ) -> Result<(), CoreError> {
        self.write_json(&RpcOutgoingResponse::err(id, code, message))
    }

    /// Returns `true` once the process transport has closed or exited.
    pub fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }

    /// Returns a UTF-8-safe bounded tail (up to 4 KiB) of captured stderr output.
    pub fn stderr_tail(&self) -> String {
        format_stderr_tail(&self.inner.stderr_ring)
    }

    /// Returns the OS process ID of the backing subprocess, if known.
    pub fn pid(&self) -> Option<u32> {
        self.inner.pid
    }

    /// Closes stdin, invokes the shutdown hook once, and joins background reader threads safely.
    pub fn close(&self) {
        let tail = format_stderr_tail(&self.inner.stderr_ring);
        let reason = if tail.is_empty() {
            "acp process closed".to_string()
        } else {
            format!("acp process closed (stderr: {tail})")
        };
        self.inner.mark_closed_and_drain(&reason);
        self.inner.close_writer_and_shutdown();
        self.inner.join_reader_if_not_current();
    }

    fn write_json<T: Serialize>(&self, payload: &T) -> Result<(), CoreError> {
        if self.is_closed() {
            return Err(CoreError::Acp(self.inner.closed_error_message()));
        }
        let mut line = serde_json::to_vec(payload)
            .map_err(|e| CoreError::Acp(format!("serialize JSON-RPC message: {e}")))?;
        line.push(b'\n');

        let write_res = {
            let mut writer_guard = lock_unpoisoned(&self.inner.writer);
            match writer_guard.as_mut() {
                Some(writer) => writer.write_all(&line).and_then(|()| writer.flush()),
                None => return Err(CoreError::Acp(self.inner.closed_error_message())),
            }
        };
        if let Err(err) = write_res {
            let tail = format_stderr_tail(&self.inner.stderr_ring);
            let msg = if tail.is_empty() {
                format!("write JSON-RPC message: {err}")
            } else {
                format!("write JSON-RPC message: {err} (stderr: {tail})")
            };
            return Err(CoreError::Acp(msg));
        }
        Ok(())
    }
}

impl Drop for AcpProcess {
    fn drop(&mut self) {
        self.close();
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn join_handle_if_not_current(slot: &Mutex<Option<JoinHandle<()>>>) {
    join_handle_if_not_current_with_timeout(slot, ACP_READER_JOIN_TIMEOUT);
}

fn join_handle_if_not_current_with_timeout(
    slot: &Mutex<Option<JoinHandle<()>>>,
    timeout: Duration,
) {
    let current_id = thread::current().id();
    let handle = {
        let mut guard = lock_unpoisoned(slot);
        match guard.take() {
            Some(h) if h.thread().id() == current_id => {
                guard.replace(h);
                None
            }
            other => other,
        }
    };
    let Some(h) = handle else {
        return;
    };
    let deadline = Instant::now() + timeout;
    while !h.is_finished() && Instant::now() < deadline {
        thread::sleep(ACP_READER_JOIN_POLL_INTERVAL);
    }
    if h.is_finished() {
        let _ = h.join();
    } else {
        eprintln!(
            "[agent-desk-core] warning: ACP reader thread did not exit within {}ms; detaching to avoid blocking shutdown",
            timeout.as_millis()
        );
        drop(h);
    }
}

fn rpc_id_key(id: &Value) -> Option<String> {
    match id {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        _ => None,
    }
}

fn run_stdout_loop(
    stdout: Box<dyn Read + Send>,
    inner: &AcpProcessInner,
    on_request: &Arc<dyn Fn(Value, String, Value) + Send + Sync>,
    on_notification: &Arc<dyn Fn(String, Value) + Send + Sync>,
) -> Option<std::io::Error> {
    let mut reader = BufReader::new(stdout);
    let mut raw_line = Vec::new();
    loop {
        raw_line.clear();
        match reader.read_until(b'\n', &mut raw_line) {
            Ok(0) => return None,
            Ok(_) => {
                let text = String::from_utf8_lossy(&raw_line);
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = parse_rpc_line(trimmed) else {
                    continue;
                };
                match msg {
                    RpcIncoming::Response { id, result, error } => {
                        let outcome = match error {
                            Some(err) => Err(CoreError::Acp(err.to_string())),
                            None => Ok(result.unwrap_or(Value::Null)),
                        };
                        inner.deliver_response(&id, outcome);
                    }
                    RpcIncoming::Request { id, method, params } => {
                        on_request(id, method, params);
                    }
                    RpcIncoming::Notification { method, params } => {
                        on_notification(method, params);
                    }
                }
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Some(err),
        }
    }
}

fn read_stderr_loop(mut stderr: Box<dyn Read + Send>, ring: &Mutex<VecDeque<u8>>) {
    let mut buf = [0u8; 1024];
    loop {
        match stderr.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => push_stderr_bytes(ring, &buf[..n]),
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

fn push_stderr_bytes(ring: &Mutex<VecDeque<u8>>, data: &[u8]) {
    if data.is_empty() {
        return;
    }
    let mut guard = lock_unpoisoned(ring);
    if data.len() >= STDERR_RING_CAPACITY {
        guard.clear();
        guard.extend(&data[data.len() - STDERR_RING_CAPACITY..]);
        return;
    }
    let overflow = (guard.len() + data.len()).saturating_sub(STDERR_RING_CAPACITY);
    if overflow > 0 {
        guard.drain(..overflow);
    }
    guard.extend(data);
}

fn format_stderr_tail(ring: &Mutex<VecDeque<u8>>) -> String {
    let bytes: Vec<u8> = {
        let guard = lock_unpoisoned(ring);
        if guard.is_empty() {
            return String::new();
        }
        guard.iter().copied().collect()
    };
    let mut start = 0usize;
    while start < bytes.len() && start < 3 && (bytes[start] & 0b1100_0000) == 0b1000_0000 {
        start += 1;
    }
    String::from_utf8_lossy(&bytes[start..]).trim().to_string()
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::ffi::OsString;
    use std::fs;
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use serde_json::{Value, json};

    use super::*;
    use crate::models::CoreError;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock after epoch")
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "agent_desk_core_acp_client_{label}_{}_{unique}",
                std::process::id()
            ));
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
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(path, b"#!/bin/sh\nexit 0\n").expect("write test binary");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if executable { 0o755 } else { 0o644 };
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set permissions");
        }
    }

    struct MemPipeState {
        buf: VecDeque<u8>,
        closed: bool,
    }

    #[derive(Clone)]
    struct MemPipeControl {
        shared: Arc<(Mutex<MemPipeState>, Condvar)>,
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
        writer.write_all(&raw).expect("write test line");
        writer.flush().expect("flush test line");
    }

    #[test]
    fn build_acp_args_includes_process_per_session_and_optional_sandbox() {
        assert_eq!(
            build_acp_args("antigravity", false),
            vec![
                "acp",
                "--app-data-dir",
                "antigravity",
                "--process-per-session",
                "--sandbox",
                "--stdio",
            ]
        );
        assert_eq!(
            build_acp_args("custom-dir", true),
            vec![
                "acp",
                "--app-data-dir",
                "custom-dir",
                "--process-per-session",
                "--stdio",
            ]
        );
        assert_eq!(
            build_acp_args("  ", false),
            vec![
                "acp",
                "--app-data-dir",
                "antigravity",
                "--process-per-session",
                "--sandbox",
                "--stdio",
            ]
        );
    }

    #[test]
    fn resolve_cline_binary_prefers_home_local_bin_then_path() {
        let temp = TempDir::new("resolve-cline");
        let home_dir = temp.path().join("home");
        let home_bin = home_dir.join(".local/bin/cline");
        let path_dir = temp.path().join("bin");
        let path_bin = path_dir.join("cline");
        write_test_file(&path_bin, true);
        let joined_path = std::env::join_paths([&path_dir]).expect("join PATH");

        assert_eq!(
            resolve_cline_binary(Some(&home_dir), Some(joined_path.as_os_str())),
            Some(path_bin.clone())
        );
        write_test_file(&home_bin, true);
        assert_eq!(
            resolve_cline_binary(Some(&home_dir), Some(joined_path.as_os_str())),
            Some(home_bin)
        );
        assert_eq!(
            resolve_cline_binary(Some(&home_dir), Some(OsString::new().as_os_str())),
            Some(home_dir.join(".local/bin/cline"))
        );
    }

    #[test]
    fn resolve_cursor_binary_prefers_grok_then_cursor_agent() {
        let temp = TempDir::new("resolve-cursor");
        let home_dir = temp.path().join("home");
        let path_dir = temp.path().join("bin");
        let cursor_agent = path_dir.join("cursor-agent");
        let grok = path_dir.join("grok");
        write_test_file(&cursor_agent, true);
        let joined_path = std::env::join_paths([&path_dir]).expect("join PATH");

        // `cursor-agent` only.
        assert_eq!(
            resolve_cursor_binary(Some(&home_dir), Some(joined_path.as_os_str())),
            Some(cursor_agent)
        );
        // `grok` wins when both are present.
        write_test_file(&grok, true);
        assert_eq!(
            resolve_cursor_binary(Some(&home_dir), Some(joined_path.as_os_str())),
            Some(grok)
        );
        // Non-executable `grok` in ~/.local/bin is skipped; generic `agent` is never accepted.
        let non_exec_home_grok = home_dir.join(".local/bin/grok");
        write_test_file(&non_exec_home_grok, false);
        let agent_bin = path_dir.join("agent");
        write_test_file(&agent_bin, true);
        assert!(
            resolve_cursor_binary(Some(&home_dir), Some(OsString::new().as_os_str())).is_none()
        );
        // Executable `cursor-agent` in ~/.local/bin is picked up.
        let home_cursor = home_dir.join(".local/bin/cursor-agent");
        write_test_file(&home_cursor, true);
        assert_eq!(
            resolve_cursor_binary(Some(&home_dir), Some(OsString::new().as_os_str())),
            Some(home_cursor)
        );
    }

    #[test]
    fn resolve_devin_binary_finds_home_then_path() {
        let temp = TempDir::new("resolve-devin");
        let home_dir = temp.path().join("home");
        let path_dir = temp.path().join("bin");
        let path_bin = path_dir.join("devin");
        let home_bin = home_dir.join(".local/bin/devin");
        write_test_file(&path_bin, true);
        let joined_path = std::env::join_paths([&path_dir]).expect("join PATH");

        assert_eq!(
            resolve_devin_binary(Some(&home_dir), Some(joined_path.as_os_str())),
            Some(path_bin.clone())
        );
        write_test_file(&home_bin, true);
        assert_eq!(
            resolve_devin_binary(Some(&home_dir), Some(joined_path.as_os_str())),
            Some(home_bin)
        );
    }

    #[test]
    fn resolve_opencode_binary_finds_home_then_path() {
        let temp = TempDir::new("resolve-opencode");
        let home_dir = temp.path().join("home");
        let path_dir = temp.path().join("bin");
        let path_bin = path_dir.join("opencode");
        let home_bin = home_dir.join(".local/bin/opencode");
        write_test_file(&path_bin, true);
        let joined_path = std::env::join_paths([&path_dir]).expect("join PATH");

        assert_eq!(
            resolve_opencode_binary(Some(&home_dir), Some(joined_path.as_os_str())),
            Some(path_bin.clone())
        );
        write_test_file(&home_bin, true);
        assert_eq!(
            resolve_opencode_binary(Some(&home_dir), Some(joined_path.as_os_str())),
            Some(home_bin)
        );
    }

    #[test]
    fn opencode_acp_args_use_acp_subcommand() {
        assert_eq!(build_opencode_acp_args(), vec!["acp".to_string()]);
    }

    #[test]
    fn cursor_and_devin_acp_args_match_binary() {
        assert_eq!(
            build_cursor_acp_args(Path::new("/usr/local/bin/grok")),
            vec!["agent".to_string(), "stdio".to_string()]
        );
        assert_eq!(
            build_cursor_acp_args(Path::new("/usr/local/bin/GROK.exe")),
            vec!["agent".to_string(), "stdio".to_string()]
        );
        assert_eq!(
            build_cursor_acp_args(Path::new("/usr/local/bin/cursor-agent")),
            vec!["acp".to_string()]
        );
        assert_eq!(
            build_devin_acp_args(),
            vec![
                "acp".to_string(),
                "--process-model".to_string(),
                "in-process".to_string(),
            ]
        );
    }

    #[test]
    fn starter_with_env_defaults_to_start_and_default_starter_injects_env() {
        struct LegacyStarter;
        impl AcpStarter for LegacyStarter {
            fn start(&self, _binary: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
                Err(CoreError::Acp("legacy start used".to_string()))
            }
        }
        let err = LegacyStarter
            .start_with_env("bin", &[], &[("K".into(), "V".into())])
            .expect_err("legacy starter error");
        assert!(err.to_string().contains("legacy start used"));

        let transport = DefaultAcpStarter
            .start_with_env(
                "/bin/sh",
                &["-c".to_string(), "printf %s \"$TEST_ACP_ENV\"".to_string()],
                &[("TEST_ACP_ENV".to_string(), "yes".to_string())],
            )
            .expect("spawn sh");
        let mut out = String::new();
        let mut stdout = transport.stdout;
        stdout.read_to_string(&mut out).expect("read stdout");
        assert_eq!(out, "yes");
        (transport.shutdown)();
    }

    #[test]
    fn resolve_agy_binary_prefers_home_local_bin_then_path() {
        let temp = TempDir::new("resolve");
        let home_dir = temp.path().join("home");
        let home_bin = home_dir.join(".local/bin/agy");
        let path_dir_1 = temp.path().join("bin1");
        let path_dir_2 = temp.path().join("bin2");
        let path_bin_1 = path_dir_1.join("agy");
        let path_bin_2 = path_dir_2.join("agy");
        let fallback_1 = temp.path().join("homebrew/bin/agy");
        let fallback_2 = temp.path().join("usr_local/bin/agy");

        // Directory or non-executable file named `agy` must be skipped.
        fs::create_dir_all(&home_bin).expect("create dir named agy");
        write_test_file(&path_bin_1, false);
        write_test_file(&path_bin_2, true);
        write_test_file(&fallback_1, true);
        write_test_file(&fallback_2, true);

        let joined_path: OsString =
            std::env::join_paths([&path_dir_1, &path_dir_2]).expect("join temp PATH entries");

        // Skips dir in ~/.local/bin/agy and non-executable in bin1, finds bin2.
        assert_eq!(
            resolve_agy_binary(Some(&home_dir), Some(joined_path.as_os_str())),
            Some(path_bin_2.clone())
        );

        // Now place a real executable at ~/.local/bin/agy and bin1/agy: home wins over PATH.
        fs::remove_dir_all(&home_bin).expect("remove dir named agy");
        write_test_file(&home_bin, true);
        write_test_file(&path_bin_1, true);
        assert_eq!(
            resolve_agy_binary(Some(&home_dir), Some(joined_path.as_os_str())),
            Some(home_bin)
        );

        // Without home, PATH order picks bin1 first.
        assert_eq!(
            resolve_agy_binary(None, Some(joined_path.as_os_str())),
            Some(path_bin_1)
        );

        // Fallback list checks in order when neither home nor PATH has `agy`.
        assert_eq!(
            resolve_agy_binary_with_fallbacks(None, None, &[&fallback_1, &fallback_2]),
            Some(fallback_1)
        );
        assert_eq!(
            resolve_agy_binary_with_fallbacks(
                None,
                None,
                &[&temp.path().join("missing/agy"), &fallback_2],
            ),
            Some(fallback_2)
        );
        assert_eq!(
            resolve_agy_binary_with_fallbacks(None, None, &[&temp.path().join("missing/agy")]),
            None
        );
    }

    #[test]
    fn acp_process_correlates_calls_dispatches_requests_and_notifications_and_handles_eof() {
        let (stdin_r, stdin_w, stdin_ctrl) = mem_pipe();
        let (stdout_r, mut stdout_w, stdout_ctrl) = mem_pipe();
        let (stderr_r, mut stderr_w, stderr_ctrl) = mem_pipe();

        let transport = AcpTransport {
            stdin: Box::new(stdin_w),
            stdout: Box::new(stdout_r),
            stderr: Some(Box::new(stderr_r)),
            pid: None,
            shutdown: Box::new(move || {
                stdin_ctrl.force_close();
                stdout_ctrl.force_close();
                stderr_ctrl.force_close();
            }),
        };

        let (req_tx, req_rx) = mpsc::channel();
        let (notif_tx, notif_rx) = mpsc::channel();
        let (exit_tx, exit_rx) = mpsc::channel();

        let proc = Arc::new(AcpProcess::spawn(
            transport,
            Arc::new(move |id, method, params| {
                let _ = req_tx.send((id, method, params));
            }),
            Arc::new(move |method, params| {
                let _ = notif_tx.send((method, params));
            }),
            Arc::new(move |reason| {
                let _ = exit_tx.send(reason);
            }),
        ));

        let proc_for_server_resp = Arc::clone(&proc);
        let server_thread = thread::spawn(move || {
            let mut reader = BufReader::new(stdin_r);
            let mut line = String::new();

            // 1. Expect initialize request (id: 1)
            reader.read_line(&mut line).expect("read initialize");
            let init_req: Value = serde_json::from_str(&line).expect("parse initialize");
            assert_eq!(init_req["method"], "initialize");
            let init_id = init_req["id"].clone();

            // Send notification + server request before replying to initialize
            write_json_line(
                &mut stdout_w,
                &json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": { "sessionId": "s-1", "update": { "title": "Booting" } }
                }),
            );
            write_json_line(
                &mut stdout_w,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 99,
                    "method": "session/request_permission",
                    "params": { "sessionId": "s-1" }
                }),
            );
            write_json_line(
                &mut stdout_w,
                &json!({
                    "jsonrpc": "2.0",
                    "id": init_id,
                    "result": { "protocolVersion": 1 }
                }),
            );

            // 2. Read client's response to server request id 99
            line.clear();
            reader
                .read_line(&mut line)
                .expect("read permission response");
            let perm_resp: Value = serde_json::from_str(&line).expect("parse permission response");
            assert_eq!(perm_resp["id"], 99);
            assert_eq!(perm_resp["result"]["outcome"]["outcome"], "selected");

            // 2b. Send unsupported server request id 100 and expect respond_error
            write_json_line(
                &mut stdout_w,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 100,
                    "method": "unknown/callback",
                    "params": {}
                }),
            );
            line.clear();
            reader.read_line(&mut line).expect("read error response");
            let err_resp: Value = serde_json::from_str(&line).expect("parse error response");
            assert_eq!(err_resp["id"], 100);
            assert_eq!(err_resp["error"]["code"], -32601);
            assert_eq!(err_resp["error"]["message"], "unsupported client method");

            // 3. Expect session/new (id: 2) and reply using stringified integer id
            line.clear();
            reader.read_line(&mut line).expect("read session/new");
            let new_req: Value = serde_json::from_str(&line).expect("parse session/new");
            assert_eq!(new_req["method"], "session/new");
            let str_id = new_req["id"].as_u64().expect("numeric id").to_string();
            write_json_line(
                &mut stdout_w,
                &json!({
                    "jsonrpc": "2.0",
                    "id": str_id,
                    "result": { "sessionId": "sess-42" }
                }),
            );

            // 4. Expect failing rpc call (id: 3) and return JSON-RPC error
            line.clear();
            reader.read_line(&mut line).expect("read failing rpc");
            let err_req: Value = serde_json::from_str(&line).expect("parse failing rpc");
            write_json_line(
                &mut stdout_w,
                &json!({
                    "jsonrpc": "2.0",
                    "id": err_req["id"],
                    "error": { "code": -32601, "message": "method unsupported" }
                }),
            );

            // 5. Expect notification, then an in-flight request that crashes mid-flight with stderr
            line.clear();
            reader.read_line(&mut line).expect("read notify");
            let notif_msg: Value = serde_json::from_str(&line).expect("parse notify");
            assert_eq!(notif_msg["method"], "session/cancel");
            assert!(notif_msg.get("id").is_none());

            line.clear();
            reader.read_line(&mut line).expect("read crash request");
            let crash_req: Value = serde_json::from_str(&line).expect("parse crash request");
            assert_eq!(crash_req["method"], "session/prompt");

            stderr_w
                .write_all(b"fatal crash: broken pipe\n")
                .expect("write stderr");
            stderr_w.flush().expect("flush stderr");
            drop(stderr_w);
            drop(stdout_w);
        });

        let cancel = AtomicBool::new(false);
        let init_res = proc
            .call_with_cancel(
                "initialize",
                json!({ "protocolVersion": 1 }),
                &cancel,
                Duration::from_secs(2),
            )
            .expect("initialize should succeed");
        assert_eq!(init_res["protocolVersion"], 1);

        let (notif_method, notif_params) = notif_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("notification received");
        assert_eq!(notif_method, "session/update");
        assert_eq!(notif_params["sessionId"], "s-1");

        let (req_id, req_method, _req_params) = req_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("request received");
        assert_eq!(req_id, json!(99));
        assert_eq!(req_method, "session/request_permission");
        proc_for_server_resp
            .respond_result(req_id, json!({ "outcome": { "outcome": "selected" } }))
            .expect("respond_result should succeed");

        let (req2_id, req2_method, _req2_params) = req_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("second request received");
        assert_eq!(req2_id, json!(100));
        assert_eq!(req2_method, "unknown/callback");
        proc_for_server_resp
            .respond_error(req2_id, -32601, "unsupported client method")
            .expect("respond_error should succeed");

        let new_res = proc
            .call_with_cancel(
                "session/new",
                json!({ "cwd": "/tmp" }),
                &cancel,
                Duration::from_secs(2),
            )
            .expect("stringified id response should correlate");
        assert_eq!(new_res["sessionId"], "sess-42");

        let rpc_err = proc
            .call_with_cancel("unknown/method", json!({}), &cancel, Duration::from_secs(2))
            .expect_err("rpc error should return CoreError::Acp");
        assert!(matches!(rpc_err, CoreError::Acp(_)));
        assert!(rpc_err.to_string().contains("method unsupported"));

        proc.notify("session/cancel", json!({ "sessionId": "sess-42" }))
            .expect("notify should succeed");

        let inflight_err = proc
            .call_with_cancel(
                "session/prompt",
                json!({ "sessionId": "sess-42" }),
                &cancel,
                Duration::from_secs(2),
            )
            .expect_err("in-flight call should wake on EOF with stderr tail");
        assert!(
            inflight_err
                .to_string()
                .contains("fatal crash: broken pipe"),
            "in-flight EOF error should include stderr tail, got: {inflight_err}"
        );

        server_thread.join().expect("server thread finishes");
        let exit_reason = exit_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("on_exit should fire on EOF");
        assert!(
            exit_reason.contains("fatal crash: broken pipe"),
            "exit reason should include stderr tail, got: {exit_reason}"
        );
        assert!(proc.is_closed());
        assert!(proc.stderr_tail().contains("fatal crash: broken pipe"));

        let post_eof_err = proc
            .call_with_cancel("ping", json!({}), &cancel, Duration::from_millis(200))
            .expect_err("call after EOF should fail");
        assert!(
            post_eof_err
                .to_string()
                .contains("fatal crash: broken pipe")
        );
        proc.close();
    }

    #[test]
    fn acp_process_call_with_cancel_aborts_promptly_when_cancel_flag_is_set() {
        let (stdin_r, stdin_w, stdin_ctrl) = mem_pipe();
        let (stdout_r, mut stdout_w, stdout_ctrl) = mem_pipe();

        let transport = AcpTransport {
            stdin: Box::new(stdin_w),
            stdout: Box::new(stdout_r),
            stderr: None,
            pid: None,
            shutdown: Box::new(move || {
                stdin_ctrl.force_close();
                stdout_ctrl.force_close();
            }),
        };

        let proc = AcpProcess::spawn(
            transport,
            Arc::new(|_, _, _| {}),
            Arc::new(|_, _| {}),
            Arc::new(|_| {}),
        );

        let server_thread = thread::spawn(move || {
            let mut reader = BufReader::new(stdin_r);
            let mut line = String::new();
            // 1. Swallow first request ("session/prompt") without replying
            reader.read_line(&mut line).expect("read cancelled request");
            // 2. Reply normally to second request ("ping")
            line.clear();
            if reader.read_line(&mut line).is_ok() && !line.trim().is_empty() {
                let req: Value = serde_json::from_str(&line).expect("parse ping");
                write_json_line(
                    &mut stdout_w,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": req["id"],
                        "result": { "pong": true }
                    }),
                );
            }
        });

        // Pre-set cancel flag returns immediately without blocking.
        let preset_cancel = AtomicBool::new(true);
        let pre_err = proc
            .call_with_cancel(
                "session/prompt",
                json!({}),
                &preset_cancel,
                Duration::from_secs(5),
            )
            .expect_err("pre-cancelled call must error");
        assert!(matches!(pre_err, CoreError::Acp(_)));

        // Cancelling mid-flight wakes within ~50ms polling slice.
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_clone = Arc::clone(&cancel_flag);
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(35));
            cancel_clone.store(true, Ordering::Release);
        });

        let started = Instant::now();
        let err = proc
            .call_with_cancel(
                "session/prompt",
                json!({}),
                &cancel_flag,
                Duration::from_secs(5),
            )
            .expect_err("cancelled call must return Err");
        let elapsed = started.elapsed();
        trigger.join().expect("trigger join");
        assert!(matches!(err, CoreError::Acp(_)));
        assert!(
            elapsed < Duration::from_secs(1),
            "cancel should abort promptly, took {elapsed:?}"
        );

        // Process remains usable after a cancelled call and cleans up pending entry.
        let no_cancel = AtomicBool::new(false);
        let pong = proc
            .call_with_cancel("ping", json!({}), &no_cancel, Duration::from_secs(2))
            .expect("subsequent call after cancel should succeed");
        assert_eq!(pong["pong"], true);

        proc.close();
        server_thread.join().expect("server thread join");
    }

    #[test]
    fn acp_process_timeout_cleans_up_pending_and_stderr_ring_trims_utf8_safely() {
        let (stdin_r, stdin_w, stdin_ctrl) = mem_pipe();
        let (stdout_r, mut stdout_w, stdout_ctrl) = mem_pipe();
        let (stderr_r, mut stderr_w, stderr_ctrl) = mem_pipe();

        let transport = AcpTransport {
            stdin: Box::new(stdin_w),
            stdout: Box::new(stdout_r),
            stderr: Some(Box::new(stderr_r)),
            pid: None,
            shutdown: Box::new(move || {
                stdin_ctrl.force_close();
                stdout_ctrl.force_close();
                stderr_ctrl.force_close();
            }),
        };

        let proc = AcpProcess::spawn(
            transport,
            Arc::new(|_, _, _| {}),
            Arc::new(|_, _| {}),
            Arc::new(|_| {}),
        );

        // Write > 4 KiB starting with 2 ASCII bytes + multi-byte emoji so 4096-byte ring
        // slices inside a 4-byte UTF-8 sequence.
        let mut noisy = Vec::from(b"xx".as_slice());
        for _ in 0..1200 {
            noisy.extend_from_slice("🚀".as_bytes());
        }
        noisy.extend_from_slice(b"\nfinal stderr line\n");
        stderr_w.write_all(&noisy).expect("write noisy stderr");
        stderr_w.flush().expect("flush noisy stderr");
        drop(stderr_w);

        let server_thread = thread::spawn(move || {
            let mut reader = BufReader::new(stdin_r);
            let mut line = String::new();
            // Read first request, wait longer than caller's timeout, then send late reply.
            reader.read_line(&mut line).expect("read timed-out req");
            let timed_out_req: Value = serde_json::from_str(&line).expect("parse timed-out req");
            thread::sleep(Duration::from_millis(80));
            write_json_line(
                &mut stdout_w,
                &json!({
                    "jsonrpc": "2.0",
                    "id": timed_out_req["id"],
                    "result": { "late": true }
                }),
            );

            // Answer second request cleanly.
            line.clear();
            if reader.read_line(&mut line).is_ok() && !line.trim().is_empty() {
                let req: Value = serde_json::from_str(&line).expect("parse second req");
                write_json_line(
                    &mut stdout_w,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": req["id"],
                        "result": { "ok": true }
                    }),
                );
            }
        });

        let cancel = AtomicBool::new(false);
        let timeout_err = proc
            .call_with_cancel("slow/op", json!({}), &cancel, Duration::from_millis(30))
            .expect_err("slow call should time out");
        assert!(matches!(timeout_err, CoreError::Acp(_)));

        let second = proc
            .call_with_cancel("fast/op", json!({}), &cancel, Duration::from_secs(2))
            .expect("call after timeout + late response should succeed");
        assert_eq!(second["ok"], true);

        proc.close();
        server_thread.join().expect("server thread join");

        let tail = proc.stderr_tail();
        assert!(
            tail.len() <= 4096,
            "stderr tail exceeded 4 KiB: {}",
            tail.len()
        );
        assert!(tail.contains("final stderr line"));
        assert!(
            !tail.contains('\u{FFFD}'),
            "UTF-8 ring trim must not emit replacement character"
        );
    }

    #[test]
    fn acp_process_close_is_idempotent_and_safe_from_on_exit_callback() {
        let (stdin_r, stdin_w, stdin_ctrl) = mem_pipe();
        let (stdout_r, stdout_w, stdout_ctrl) = mem_pipe();

        let proc_slot: Arc<OnceLock<Arc<AcpProcess>>> = Arc::new(OnceLock::new());
        let proc_slot_cb = Arc::clone(&proc_slot);
        let (done_tx, done_rx) = mpsc::channel();

        let transport = AcpTransport {
            stdin: Box::new(stdin_w),
            stdout: Box::new(stdout_r),
            stderr: None,
            pid: None,
            shutdown: Box::new(move || {
                stdin_ctrl.force_close();
                stdout_ctrl.force_close();
            }),
        };

        let proc = Arc::new(AcpProcess::spawn(
            transport,
            Arc::new(|_, _, _| {}),
            Arc::new(|_, _| {}),
            Arc::new(move |_reason| {
                if let Some(p) = proc_slot_cb.get() {
                    // Must not deadlock when close() is invoked from inside on_exit (reader thread).
                    p.close();
                    p.close();
                }
                let _ = done_tx.send(());
            }),
        ));
        let _ = proc_slot.set(Arc::clone(&proc));

        drop(stdin_r);
        drop(stdout_w);

        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("on_exit callback should complete without deadlock");

        // Idempotent close from outside thread also succeeds cleanly.
        proc.close();
        proc.close();
        assert!(proc.is_closed());
    }

    #[test]
    fn default_acp_starter_returns_acp_error_for_missing_binary() {
        let starter = DefaultAcpStarter;
        let err = starter
            .start(
                "/nonexistent/agent_desk_missing_agy_binary",
                &build_acp_args("antigravity", false),
            )
            .expect_err("missing binary must return CoreError::Acp");
        assert!(matches!(err, CoreError::Acp(_)));
    }

    struct BlockedUntilShutdownWriter {
        started_tx: Option<mpsc::Sender<()>>,
        gate: Arc<(Mutex<bool>, Condvar)>,
    }

    impl Write for BlockedUntilShutdownWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            if let Some(tx) = self.started_tx.take() {
                let _ = tx.send(());
            }
            let (lock, cvar) = &*self.gate;
            let mut unblocked = lock.lock().expect("writer gate lock");
            let deadline = Instant::now() + Duration::from_secs(2);
            while !*unblocked {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                let (next_guard, wait_res) = cvar
                    .wait_timeout(unblocked, remaining)
                    .expect("writer gate wait");
                unblocked = next_guard;
                if wait_res.timed_out() && !*unblocked {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "test safety timeout before shutdown ran",
                    ));
                }
            }
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "pipe closed by shutdown",
            ))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn acp_process_close_unblocks_when_stdin_write_is_blocked() {
        let (stdout_r, _stdout_w, stdout_ctrl) = mem_pipe();
        let (started_tx, started_rx) = mpsc::channel();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let gate_for_shutdown = Arc::clone(&gate);

        let transport = AcpTransport {
            stdin: Box::new(BlockedUntilShutdownWriter {
                started_tx: Some(started_tx),
                gate,
            }),
            stdout: Box::new(stdout_r),
            stderr: None,
            pid: None,
            shutdown: Box::new(move || {
                let (lock, cvar) = &*gate_for_shutdown;
                let mut unblocked = lock.lock().expect("shutdown gate lock");
                *unblocked = true;
                cvar.notify_all();
                drop(unblocked);
                stdout_ctrl.force_close();
            }),
        };

        let proc = Arc::new(AcpProcess::spawn(
            transport,
            Arc::new(|_, _, _| {}),
            Arc::new(|_, _| {}),
            Arc::new(|_| {}),
        ));

        let proc_writer = Arc::clone(&proc);
        let write_handle =
            thread::spawn(move || proc_writer.notify("session/prompt", json!({ "text": "big" })));

        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("write should enter BlockedUntilShutdownWriter");

        let proc_closer = Arc::clone(&proc);
        let (closed_tx, closed_rx) = mpsc::channel();
        let close_handle = thread::spawn(move || {
            proc_closer.close();
            let _ = closed_tx.send(());
        });

        closed_rx
            .recv_timeout(Duration::from_millis(500))
            .expect("close() must run shutdown without deadlocking on blocked writer");

        close_handle.join().expect("close thread joins");
        let write_err = write_handle
            .join()
            .expect("write thread joins")
            .expect_err("blocked write must fail after shutdown");
        assert!(matches!(write_err, CoreError::Acp(_)));
        assert!(proc.is_closed());
    }

    #[test]
    fn join_handle_if_not_current_with_timeout_joins_fast_thread() {
        let finished = Arc::new(AtomicBool::new(false));
        let finished_bg = Arc::clone(&finished);
        let handle = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            finished_bg.store(true, Ordering::SeqCst);
        });
        let slot = Mutex::new(Some(handle));
        let start = Instant::now();
        join_handle_if_not_current_with_timeout(&slot, Duration::from_secs(1));
        assert!(finished.load(Ordering::SeqCst));
        assert!(start.elapsed() < Duration::from_millis(500));
        assert!(lock_unpoisoned(&slot).is_none());
    }

    #[test]
    fn join_handle_if_not_current_with_timeout_detaches_stuck_thread() {
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let handle = thread::spawn(move || {
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
        });
        let slot = Mutex::new(Some(handle));
        let start = Instant::now();
        join_handle_if_not_current_with_timeout(&slot, Duration::from_millis(80));
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(70));
        assert!(elapsed < Duration::from_millis(600));
        assert!(lock_unpoisoned(&slot).is_none());
        let _ = release_tx.send(());
    }

    #[test]
    fn acp_process_exposes_transport_pid() {
        for expected in [Some(4242), None] {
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
            let proc = AcpProcess::spawn(
                transport,
                Arc::new(|_, _, _| {}),
                Arc::new(|_, _| {}),
                Arc::new(|_| {}),
            );
            assert_eq!(proc.pid(), expected);
            proc.close();
        }
    }
}
