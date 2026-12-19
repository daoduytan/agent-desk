use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

const MAX_RECENT_LOG_LINES: usize = 32;
const DEFAULT_NGROK_WEB_ADDR: &str = "127.0.0.1:4040";
const NGROK_API_TIMEOUT: Duration = Duration::from_secs(1);
const NGROK_API_POLL_INTERVAL: Duration = Duration::from_millis(500);
const NGROK_API_MAX_ATTEMPTS: usize = 30;
const MAX_HTTP_RESPONSE_BYTES: usize = 64 * 1024;

/// Live lifecycle state of the optional ngrok HTTPS tunnel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum TunnelState {
    Stopped,
    Starting,
    Running {
        #[serde(rename = "publicUrl")]
        public_url: String,
    },
    Error {
        message: String,
    },
}

/// Structured event extracted from a single `ngrok --log-format=json` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NgrokLogEvent {
    TunnelStarted { url: String },
    WebAddr { addr: String },
    Error { message: String },
}

/// Abstraction over the tunnel subprocess so tests never spawn real `ngrok`.
pub trait TunnelBackend: Send + Sync {
    /// Starts an HTTPS tunnel forwarding to local TCP `port`.
    fn start(
        &self,
        port: u16,
        on_state: Arc<dyn Fn(TunnelState) + Send + Sync>,
    ) -> Result<(), String>;

    /// Stops any active tunnel subprocess cleanly.
    fn stop(&self);
}

type TunnelListener = Arc<dyn Fn(TunnelState) + Send + Sync>;

/// Thread-safe coordinator for starting, stopping, and observing the ngrok tunnel.
///
/// Uses a monotonic generation counter so stale async callbacks from an earlier
/// process cannot overwrite newer `Stopped` / `Starting` / `Running` states.
pub struct NgrokTunnelManager {
    backend: Arc<dyn TunnelBackend>,
    state: Arc<Mutex<TunnelState>>,
    generation: Arc<AtomicU64>,
    listeners: Arc<Mutex<Vec<TunnelListener>>>,
}

impl NgrokTunnelManager {
    /// Creates a manager backed by the real `ngrok` CLI subprocess backend.
    pub fn new_default(home_dir: Option<PathBuf>) -> Self {
        Self::with_backend(Arc::new(NgrokProcessBackend::new(home_dir)))
    }

    /// Creates a manager backed by a custom [`TunnelBackend`] (used in tests).
    pub fn with_backend(backend: Arc<dyn TunnelBackend>) -> Self {
        Self {
            backend,
            state: Arc::new(Mutex::new(TunnelState::Stopped)),
            generation: Arc::new(AtomicU64::new(0)),
            listeners: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Returns the latest tunnel state.
    pub fn state(&self) -> TunnelState {
        lock_unpoisoned(&self.state).clone()
    }

    /// Registers a listener invoked whenever the tunnel state transitions.
    pub fn subscribe(&self, listener: TunnelListener) {
        lock_unpoisoned(&self.listeners).push(listener);
    }

    /// Starts (or restarts) the tunnel targeting `port`, returning the resulting immediate state.
    pub fn start(&self, port: u16) -> TunnelState {
        let current_gen = self
            .generation
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);
        self.backend.stop();
        self.set_state_if_gen(current_gen, TunnelState::Starting);

        let state_arc = Arc::clone(&self.state);
        let gen_arc = Arc::clone(&self.generation);
        let listeners_arc = Arc::clone(&self.listeners);
        let cb: TunnelListener = Arc::new(move |next_state| {
            if gen_arc.load(Ordering::SeqCst) != current_gen {
                return;
            }
            {
                let mut guard = lock_unpoisoned(&state_arc);
                *guard = next_state.clone();
            }
            notify_listeners(&listeners_arc, &next_state);
        });

        if let Err(err) = self.backend.start(port, cb) {
            let err_state = TunnelState::Error { message: err };
            self.set_state_if_gen(current_gen, err_state.clone());
            return err_state;
        }

        self.state()
    }

    /// Stops any active tunnel and transitions immediately to [`TunnelState::Stopped`].
    pub fn stop(&self) -> TunnelState {
        let current_gen = self
            .generation
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);
        self.backend.stop();
        self.set_state_if_gen(current_gen, TunnelState::Stopped);
        TunnelState::Stopped
    }

    fn set_state_if_gen(&self, expected_gen: u64, next_state: TunnelState) {
        if self.generation.load(Ordering::SeqCst) != expected_gen {
            return;
        }
        {
            let mut guard = lock_unpoisoned(&self.state);
            *guard = next_state.clone();
        }
        notify_listeners(&self.listeners, &next_state);
    }
}

impl Drop for NgrokTunnelManager {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn notify_listeners(listeners: &Mutex<Vec<TunnelListener>>, state: &TunnelState) {
    let snapshot: Vec<TunnelListener> = lock_unpoisoned(listeners).clone();
    for listener in snapshot {
        listener(state.clone());
    }
}

/// Resolves the `ngrok` binary path from `PATH` and common macOS install directories.
pub fn resolve_ngrok_binary(home_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("ngrok");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    for candidate in ["/opt/homebrew/bin/ngrok", "/usr/local/bin/ngrok"] {
        let path = PathBuf::from(candidate);
        if path.is_file() {
            return Some(path);
        }
    }

    if let Some(home) = home_dir {
        let candidate = home.join(".local").join("bin").join("ngrok");
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    None
}

/// Parses a single JSON log line emitted by `ngrok --log=stdout --log-format=json`.
pub fn parse_ngrok_json_log_line(line: &str) -> Option<NgrokLogEvent> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let val: Value = serde_json::from_str(trimmed).ok()?;
    let msg = val.get("msg").and_then(Value::as_str).unwrap_or("");
    let lvl = val.get("lvl").and_then(Value::as_str).unwrap_or("");

    if msg.eq_ignore_ascii_case("started tunnel")
        && let Some(url) = val
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|u| !u.is_empty())
    {
        return Some(NgrokLogEvent::TunnelStarted {
            url: url.to_string(),
        });
    }

    if msg.eq_ignore_ascii_case("starting web service")
        && let Some(addr) = val
            .get("addr")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|a| !a.is_empty())
    {
        return Some(NgrokLogEvent::WebAddr {
            addr: addr.to_string(),
        });
    }

    if let Some(err) = val
        .get("err")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        return Some(NgrokLogEvent::Error {
            message: err.to_string(),
        });
    }

    if matches!(lvl, "eror" | "error" | "crit") && !msg.trim().is_empty() {
        return Some(NgrokLogEvent::Error {
            message: msg.trim().to_string(),
        });
    }

    None
}

/// Extracts a tunnel public URL from ngrok's `/api/tunnels` JSON response, preferring `https://`.
pub fn parse_ngrok_api_tunnels_json(body: &str) -> Option<String> {
    let val: Value = serde_json::from_str(body.trim()).ok()?;
    let tunnels = val.get("tunnels")?.as_array()?;
    let mut fallback_http: Option<String> = None;

    for tunnel in tunnels {
        let Some(url) = tunnel
            .get("public_url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|u| !u.is_empty())
        else {
            continue;
        };
        if url.starts_with("https://") {
            return Some(url.to_string());
        }
        if fallback_http.is_none() {
            fallback_http = Some(url.to_string());
        }
    }

    fallback_http
}

/// Converts raw ngrok CLI errors into actionable Vietnamese guidance where recognizable.
pub fn format_ngrok_error_hint(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "ngrok thoát bất thường không kèm thông báo lỗi.".to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("err_ngrok_4018")
        || lower.contains("authtoken")
        || lower.contains("authentication failed")
    {
        return "ngrok chưa cấu hình authtoken. Chạy `ngrok config add-authtoken <TOKEN>` trong Terminal rồi thử bật lại.".to_string();
    }
    if lower.contains("err_ngrok_108") || lower.contains("simultaneous agent sessions") {
        return "Tài khoản ngrok đang đạt giới hạn phiên đồng thời (ERR_NGROK_108). Hãy tắt phiên ngrok khác rồi thử lại.".to_string();
    }
    trimmed.to_string()
}

/// Queries ngrok's local inspection endpoint (`http://<web_addr>/api/tunnels`) with bounded timeout.
pub fn query_ngrok_api_tunnels(web_addr: &str, timeout: Duration) -> Option<String> {
    let trimmed = web_addr
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }

    let addrs: Vec<_> = trimmed.to_socket_addrs().ok()?.collect();
    let mut connected: Option<TcpStream> = None;
    for addr in addrs {
        if let Ok(stream) = TcpStream::connect_timeout(&addr, timeout) {
            connected = Some(stream);
            break;
        }
    }
    let mut stream = connected?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let req = format!("GET /api/tunnels HTTP/1.1\r\nHost: {trimmed}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).ok()?;

    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    while raw.len() < MAX_HTTP_RESPONSE_BYTES {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let remaining = MAX_HTTP_RESPONSE_BYTES.saturating_sub(raw.len());
                raw.extend_from_slice(&buf[..n.min(remaining)]);
            }
            Err(_) => break,
        }
    }

    let text = String::from_utf8_lossy(&raw);
    let (_, body) = text.split_once("\r\n\r\n")?;
    let json_body = body.trim();
    if let Some(url) = parse_ngrok_api_tunnels_json(json_body) {
        return Some(url);
    }
    // Fallback if server responded with chunked encoding.
    let start = json_body.find('{')?;
    let end = json_body.rfind('}')?;
    (end >= start)
        .then(|| parse_ngrok_api_tunnels_json(&json_body[start..=end]))
        .flatten()
}

struct RunningNgrokProcess {
    child: Arc<Mutex<Child>>,
    pid: u32,
    stop_flag: Arc<AtomicBool>,
    waiter: Option<JoinHandle<()>>,
    poller: Option<JoinHandle<()>>,
}

/// Real `ngrok` subprocess backend with process-group isolation and continuous pipe draining.
pub struct NgrokProcessBackend {
    home_dir: Option<PathBuf>,
    running: Mutex<Option<RunningNgrokProcess>>,
}

impl NgrokProcessBackend {
    pub fn new(home_dir: Option<PathBuf>) -> Self {
        Self {
            home_dir,
            running: Mutex::new(None),
        }
    }
}

impl TunnelBackend for NgrokProcessBackend {
    fn start(
        &self,
        port: u16,
        on_state: Arc<dyn Fn(TunnelState) + Send + Sync>,
    ) -> Result<(), String> {
        self.stop();

        let ngrok_bin = resolve_ngrok_binary(self.home_dir.as_deref()).ok_or_else(|| {
            "Không tìm thấy `ngrok`. Cài đặt bằng `brew install ngrok/ngrok/ngrok` rồi chạy `ngrok config add-authtoken <TOKEN>`."
                .to_string()
        })?;

        let mut cmd = Command::new(&ngrok_bin);
        cmd.args([
            "http",
            &port.to_string(),
            "--log=stdout",
            "--log-format=json",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            cmd.process_group(0);
        }

        let mut child = cmd
            .spawn()
            .map_err(|err| format!("Không thể khởi chạy ngrok: {err}"))?;
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let child_arc = Arc::new(Mutex::new(child));

        let stop_flag = Arc::new(AtomicBool::new(false));
        let found_running = Arc::new(AtomicBool::new(false));
        let web_addr = Arc::new(Mutex::new(DEFAULT_NGROK_WEB_ADDR.to_string()));
        let recent_errors = Arc::new(Mutex::new(VecDeque::<String>::with_capacity(
            MAX_RECENT_LOG_LINES,
        )));

        let push_error_line = |buf: &Mutex<VecDeque<String>>, line: String| {
            let trimmed = line.trim().to_string();
            if trimmed.is_empty() {
                return;
            }
            let mut guard = lock_unpoisoned(buf);
            if guard.len() >= MAX_RECENT_LOG_LINES {
                let _ = guard.pop_front();
            }
            guard.push_back(trimmed);
        };

        let stdout_handle = stdout.map(|out| {
            let on_state = Arc::clone(&on_state);
            let found_running = Arc::clone(&found_running);
            let stop_flag = Arc::clone(&stop_flag);
            let web_addr = Arc::clone(&web_addr);
            let recent_errors = Arc::clone(&recent_errors);
            thread::Builder::new()
                .name("agent-desk-ngrok-stdout".to_string())
                .spawn(move || {
                    let reader = BufReader::new(out);
                    for line in reader.lines().map_while(Result::ok) {
                        if let Some(ev) = parse_ngrok_json_log_line(&line) {
                            match ev {
                                NgrokLogEvent::TunnelStarted { url } => {
                                    if !stop_flag.load(Ordering::SeqCst)
                                        && !found_running.swap(true, Ordering::SeqCst)
                                    {
                                        on_state(TunnelState::Running { public_url: url });
                                    }
                                }
                                NgrokLogEvent::WebAddr { addr } => {
                                    *lock_unpoisoned(&web_addr) = addr;
                                }
                                NgrokLogEvent::Error { message } => {
                                    push_error_line(&recent_errors, message);
                                }
                            }
                        } else if !line.trim_start().starts_with('{') {
                            push_error_line(&recent_errors, line);
                        }
                    }
                })
                .ok()
        });

        let stderr_handle = stderr.map(|err_pipe| {
            let recent_errors = Arc::clone(&recent_errors);
            thread::Builder::new()
                .name("agent-desk-ngrok-stderr".to_string())
                .spawn(move || {
                    let reader = BufReader::new(err_pipe);
                    for line in reader.lines().map_while(Result::ok) {
                        push_error_line(&recent_errors, line);
                    }
                })
                .ok()
        });

        let poller = {
            let on_state = Arc::clone(&on_state);
            let stop_flag = Arc::clone(&stop_flag);
            let found_running = Arc::clone(&found_running);
            let web_addr = Arc::clone(&web_addr);
            thread::Builder::new()
                .name("agent-desk-ngrok-poller".to_string())
                .spawn(move || {
                    for _ in 0..NGROK_API_MAX_ATTEMPTS {
                        if stop_flag.load(Ordering::SeqCst) || found_running.load(Ordering::SeqCst)
                        {
                            return;
                        }
                        let addr = lock_unpoisoned(&web_addr).clone();
                        if let Some(url) = query_ngrok_api_tunnels(&addr, NGROK_API_TIMEOUT) {
                            if !stop_flag.load(Ordering::SeqCst)
                                && !found_running.swap(true, Ordering::SeqCst)
                            {
                                on_state(TunnelState::Running { public_url: url });
                            }
                            return;
                        }
                        let sleep_until = Instant::now() + NGROK_API_POLL_INTERVAL;
                        while Instant::now() < sleep_until {
                            if stop_flag.load(Ordering::SeqCst)
                                || found_running.load(Ordering::SeqCst)
                            {
                                return;
                            }
                            thread::sleep(Duration::from_millis(50));
                        }
                    }
                })
                .ok()
        };

        let waiter = {
            let child_arc = Arc::clone(&child_arc);
            let stop_flag = Arc::clone(&stop_flag);
            let on_state = Arc::clone(&on_state);
            let recent_errors = Arc::clone(&recent_errors);
            let stdout_handle = stdout_handle.flatten();
            let stderr_handle = stderr_handle.flatten();
            thread::Builder::new()
                .name("agent-desk-ngrok-wait".to_string())
                .spawn(move || {
                    let exit_status = loop {
                        if stop_flag.load(Ordering::SeqCst) {
                            return;
                        }
                        let status = {
                            let mut child = lock_unpoisoned(&child_arc);
                            child.try_wait()
                        };
                        match status {
                            Ok(Some(st)) => break Some(st),
                            Ok(None) => thread::sleep(Duration::from_millis(100)),
                            Err(_) => break None,
                        }
                    };
                    stop_flag.store(true, Ordering::SeqCst);
                    if let Some(handle) = stdout_handle {
                        let _ = handle.join();
                    }
                    if let Some(handle) = stderr_handle {
                        let _ = handle.join();
                    }
                    let summary = {
                        let lines = lock_unpoisoned(&recent_errors);
                        lines.back().cloned().unwrap_or_else(|| match exit_status {
                            Some(st) => format!("ngrok exited with status {st}"),
                            None => "ngrok exited unexpectedly".to_string(),
                        })
                    };
                    on_state(TunnelState::Error {
                        message: format_ngrok_error_hint(&summary),
                    });
                })
                .ok()
        };

        *lock_unpoisoned(&self.running) = Some(RunningNgrokProcess {
            child: child_arc,
            pid,
            stop_flag,
            waiter,
            poller,
        });

        Ok(())
    }

    fn stop(&self) {
        let Some(mut proc) = lock_unpoisoned(&self.running).take() else {
            return;
        };
        proc.stop_flag.store(true, Ordering::SeqCst);
        terminate_process_group(proc.pid, &proc.child);
        if let Some(poller) = proc.poller.take() {
            let _ = poller.join();
        }
        if let Some(waiter) = proc.waiter.take() {
            let _ = waiter.join();
        }
    }
}

impl Drop for NgrokProcessBackend {
    fn drop(&mut self) {
        self.stop();
    }
}

fn terminate_process_group(pid: u32, child_arc: &Mutex<Child>) {
    #[cfg(unix)]
    {
        if let Ok(raw_pid) = i32::try_from(pid)
            && raw_pid > 0
        {
            unsafe {
                let _ = libc::kill(-raw_pid, libc::SIGKILL);
            }
        }
    }
    #[cfg(not(unix))]
    let _ = pid;

    let mut child = lock_unpoisoned(child_arc);
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    struct FakeTunnelBackend {
        start_calls: AtomicUsize,
        stop_calls: AtomicUsize,
        last_port: Mutex<Option<u16>>,
        last_cb: Mutex<Option<TunnelListener>>,
        fail_start: Mutex<Option<String>>,
    }

    impl FakeTunnelBackend {
        fn new() -> Self {
            Self {
                start_calls: AtomicUsize::new(0),
                stop_calls: AtomicUsize::new(0),
                last_port: Mutex::new(None),
                last_cb: Mutex::new(None),
                fail_start: Mutex::new(None),
            }
        }

        fn emit(&self, state: TunnelState) {
            if let Some(cb) = self.last_cb.lock().unwrap().clone() {
                cb(state);
            }
        }

        fn take_cb(&self) -> Arc<dyn Fn(TunnelState) + Send + Sync> {
            self.last_cb.lock().unwrap().clone().expect("callback set")
        }
    }

    impl TunnelBackend for FakeTunnelBackend {
        fn start(
            &self,
            port: u16,
            on_state: Arc<dyn Fn(TunnelState) + Send + Sync>,
        ) -> Result<(), String> {
            self.start_calls.fetch_add(1, Ordering::SeqCst);
            *self.last_port.lock().unwrap() = Some(port);
            *self.last_cb.lock().unwrap() = Some(on_state);
            if let Some(err) = self.fail_start.lock().unwrap().clone() {
                return Err(err);
            }
            Ok(())
        }

        fn stop(&self) {
            self.stop_calls.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn parse_ngrok_json_log_line_handles_started_web_addr_error_and_noise() {
        let started = r#"{"t":"2026-12-19T00:00:00Z","lvl":"info","msg":"started tunnel","obj":"tunnels","name":"command_line","addr":"http://localhost:7420","url":"https://alpha-123.ngrok-free.app"}"#;
        assert_eq!(
            parse_ngrok_json_log_line(started),
            Some(NgrokLogEvent::TunnelStarted {
                url: "https://alpha-123.ngrok-free.app".to_string()
            })
        );

        let web =
            r#"{"lvl":"info","msg":"starting web service","obj":"web","addr":"127.0.0.1:4041"}"#;
        assert_eq!(
            parse_ngrok_json_log_line(web),
            Some(NgrokLogEvent::WebAddr {
                addr: "127.0.0.1:4041".to_string()
            })
        );

        let err_line = r#"{"lvl":"eror","msg":"session closed","err":"authentication failed: Usage of ngrok requires a verified account and authtoken (ERR_NGROK_4018)"}"#;
        assert_eq!(
            parse_ngrok_json_log_line(err_line),
            Some(NgrokLogEvent::Error {
                message: "authentication failed: Usage of ngrok requires a verified account and authtoken (ERR_NGROK_4018)".to_string()
            })
        );

        assert_eq!(parse_ngrok_json_log_line("not json at all"), None);
        assert_eq!(
            parse_ngrok_json_log_line(r#"{"lvl":"info","msg":"other"}"#),
            None
        );
    }

    #[test]
    fn parse_ngrok_api_tunnels_json_prefers_https_and_rejects_invalid() {
        let body = r#"{
            "tunnels": [
                {"public_url": "http://demo.ngrok-free.app"},
                {"public_url": "https://demo.ngrok-free.app"}
            ]
        }"#;
        assert_eq!(
            parse_ngrok_api_tunnels_json(body).as_deref(),
            Some("https://demo.ngrok-free.app")
        );

        let http_only = r#"{"tunnels":[{"public_url":"http://only-http.ngrok-free.app"}]}"#;
        assert_eq!(
            parse_ngrok_api_tunnels_json(http_only).as_deref(),
            Some("http://only-http.ngrok-free.app")
        );

        assert_eq!(parse_ngrok_api_tunnels_json(r#"{"tunnels":[]}"#), None);
        assert_eq!(parse_ngrok_api_tunnels_json("not-json"), None);
    }

    #[test]
    fn format_ngrok_error_hint_maps_common_ngrok_errors() {
        let auth = format_ngrok_error_hint("ERR_NGROK_4018 authtoken missing");
        assert!(auth.contains("ngrok config add-authtoken"), "got: {auth}");

        let limit = format_ngrok_error_hint("ERR_NGROK_108 simultaneous agent sessions");
        assert!(
            limit.contains("phien") || limit.contains("phiên"),
            "got: {limit}"
        );

        let other = format_ngrok_error_hint("connection reset by peer");
        assert_eq!(other, "connection reset by peer");
    }

    #[test]
    fn query_ngrok_api_tunnels_reads_mock_tcp_server_with_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();

        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                        let mut buf = [0u8; 1024];
                        let _ = stream.read(&mut buf);
                        let body =
                            r#"{"tunnels":[{"public_url":"https://mock-tunnel.ngrok-free.app"}]}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        return true;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        if Instant::now() >= deadline {
                            return false;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => return false,
                }
            }
        });

        let found = query_ngrok_api_tunnels(&addr.to_string(), Duration::from_secs(1));
        assert!(
            server.join().unwrap(),
            "mock server timed out waiting for client"
        );
        assert_eq!(found.as_deref(), Some("https://mock-tunnel.ngrok-free.app"));
    }

    #[test]
    fn tunnel_manager_handles_lifecycle_errors_and_stale_generation_callbacks() {
        let backend = Arc::new(FakeTunnelBackend::new());
        let manager = NgrokTunnelManager::with_backend(backend.clone());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&seen);
        manager.subscribe(Arc::new(move |state| {
            seen_clone.lock().unwrap().push(state);
        }));

        assert_eq!(manager.state(), TunnelState::Stopped);

        // Start -> Starting -> Running -> Stopped.
        assert_eq!(manager.start(7420), TunnelState::Starting);
        let gen1_cb = backend.take_cb();
        assert_eq!(*backend.last_port.lock().unwrap(), Some(7420));

        backend.emit(TunnelState::Running {
            public_url: "https://gen1.ngrok-free.app".to_string(),
        });
        assert_eq!(
            manager.state(),
            TunnelState::Running {
                public_url: "https://gen1.ngrok-free.app".to_string()
            }
        );

        assert_eq!(manager.stop(), TunnelState::Stopped);
        assert_eq!(manager.state(), TunnelState::Stopped);

        // Stale callback from gen1 must be ignored after stop().
        gen1_cb(TunnelState::Running {
            public_url: "https://stale.ngrok-free.app".to_string(),
        });
        assert_eq!(manager.state(), TunnelState::Stopped);

        // Rapid restart: gen1_cb still ignored during gen2.
        assert_eq!(manager.start(8420), TunnelState::Starting);
        gen1_cb(TunnelState::Running {
            public_url: "https://stale-2.ngrok-free.app".to_string(),
        });
        assert_eq!(manager.state(), TunnelState::Starting);

        backend.emit(TunnelState::Running {
            public_url: "https://gen2.ngrok-free.app".to_string(),
        });
        assert_eq!(
            manager.state(),
            TunnelState::Running {
                public_url: "https://gen2.ngrok-free.app".to_string()
            }
        );

        // Backend start error surfaces TunnelState::Error.
        *backend.fail_start.lock().unwrap() = Some("ngrok not installed".to_string());
        assert_eq!(
            manager.start(8420),
            TunnelState::Error {
                message: "ngrok not installed".to_string()
            }
        );

        assert!(seen.lock().unwrap().len() >= 5);
    }
}
