use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::models::CoreError;
pub use crate::workspace::SUBAGENT_STOP_GUARD_MS;

/// Positive discovery cache TTL (`8 seconds`) matching `agent-manager`'s `lsclient.go`.
pub const LS_POSITIVE_CACHE_TTL_MS: i64 = 8_000;

/// Negative discovery cache TTL (`10 seconds`) when no Language Server process is found.
pub const LS_NEGATIVE_CACHE_TTL_MS: i64 = 10_000;

/// Maximum tail bytes (`256 KiB`) read from each Antigravity Language Server log file.
pub const LS_MAX_LOG_TAIL_BYTES: usize = 256 * 1024;

/// Maximum per-request HTTP/HTTPS timeout (`2 seconds`) for Language Server RPC calls.
pub const LS_RPC_TIMEOUT_SECS: u64 = 2;

/// Maximum timeout (`1.5 seconds`) for process/socket discovery commands (`ps`, `lsof`).
pub const LS_DISCOVERY_TIMEOUT_MS: u64 = 1_500;

/// Maximum trajectory pages fetched during `GetCascadeTrajectorySteps` fallback pagination.
pub const LS_MAX_TRAJECTORY_PAGES: usize = 50;

const COMMAND_POLL_INTERVAL: Duration = Duration::from_millis(20);
const CURL_BINARY_PATH: &str = "/usr/bin/curl";
const ALLOWED_LS_RPC_METHODS: [&str; 4] = [
    "CancelCascadeInvocation",
    "GetCascadeTrajectory",
    "GetCascadeTrajectorySteps",
    "CancelCascadeSteps",
];
const LS_LOG_RELATIVE_PATHS: [&str; 2] = [
    "Library/Logs/Antigravity/language_server.log",
    "Library/Logs/Antigravity IDE/language_server.log",
];

/// Connection metadata for a discovered local Antigravity Language Server endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LsClientConfig {
    pub address: String,
    pub csrf_token: String,
    pub use_https: bool,
}

/// Result of cancelling a running Antigravity cascade via Language Server RPC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LsCancelOutcome {
    CancelledViaInvocation { address: String },
    CancelledViaSteps { address: String, step_count: usize },
}

#[derive(Default)]
struct LsDiscoveryCache {
    last_positive_at: Option<Instant>,
    last_empty_at: Option<Instant>,
    configs: Vec<LsClientConfig>,
}

static DISCOVERY_CACHE: Mutex<LsDiscoveryCache> = Mutex::new(LsDiscoveryCache {
    last_positive_at: None,
    last_empty_at: None,
    configs: Vec::new(),
});

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Validates that `raw` is strictly a loopback `<host>:<port>` (`127.0.0.1`, `localhost`, or `[::1]`)
/// with port in `1..=65535` and no SSRF/URL/control characters.
pub fn validate_loopback_address(raw: &str) -> Result<String, CoreError> {
    if raw.chars().any(char::is_control) {
        return Err(CoreError::Ls(
            "language server address contains invalid control characters".to_string(),
        ));
    }

    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Ls(
            "language server address must not be empty".to_string(),
        ));
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '@' | '/' | '?' | '#' | '\\'))
    {
        return Err(CoreError::Ls(format!(
            "language server address `{trimmed}` contains disallowed characters"
        )));
    }

    if trimmed.starts_with('[') {
        let Some(port_str) = trimmed.strip_prefix("[::1]:") else {
            return Err(CoreError::Ls(format!(
                "language server address `{trimmed}` is not an allowed loopback address"
            )));
        };
        let port = parse_valid_port(port_str).ok_or_else(|| {
            CoreError::Ls(format!(
                "language server address `{trimmed}` has invalid port"
            ))
        })?;
        return Ok(format!("[::1]:{port}"));
    }

    let Some((host, port_str)) = trimmed.rsplit_once(':') else {
        return Err(CoreError::Ls(format!(
            "language server address `{trimmed}` must include :<port>"
        )));
    };
    let norm_host = if host == "127.0.0.1" {
        "127.0.0.1"
    } else if host.eq_ignore_ascii_case("localhost") {
        "localhost"
    } else {
        return Err(CoreError::Ls(format!(
            "language server host `{host}` is not an allowed loopback host"
        )));
    };
    let port = parse_valid_port(port_str).ok_or_else(|| {
        CoreError::Ls(format!(
            "language server address `{trimmed}` has invalid port"
        ))
    })?;
    Ok(format!("{norm_host}:{port}"))
}

fn parse_valid_port(raw: &str) -> Option<u16> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port = raw.parse::<u16>().ok()?;
    (port > 0).then_some(port)
}

/// Validates that `raw` is non-empty and free of quotes, CR/LF, NUL, whitespace, and control chars.
pub fn validate_csrf_token(raw: &str) -> Result<String, CoreError> {
    if raw.chars().any(|c| c.is_control() || c == '"') {
        return Err(CoreError::Ls(
            "CSRF token contains disallowed control or quote characters".to_string(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Ls("CSRF token must not be empty".to_string()));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(CoreError::Ls(
            "CSRF token must not contain whitespace".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

/// Parses `ps ax -o command=` output and `language_server.log` tail into candidate endpoints.
pub fn parse_ls_process_and_log_output(ps_output: &str, log_output: &str) -> Vec<LsClientConfig> {
    let log_ports = parse_log_ports(log_output);
    let mut out = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    for line in ps_output.lines() {
        if !line.contains("language_server") {
            continue;
        }
        let Some((csrf, port_flag)) = extract_ps_flags(line) else {
            continue;
        };

        if let Some(port) = port_flag {
            let addr = format!("127.0.0.1:{port}");
            if seen.insert((addr.clone(), csrf.clone())) {
                out.push(LsClientConfig {
                    address: addr,
                    csrf_token: csrf.clone(),
                    use_https: true,
                });
            }
        }

        for &(port, use_https) in log_ports.iter().rev() {
            let addr = format!("127.0.0.1:{port}");
            if seen.insert((addr.clone(), csrf.clone())) {
                out.push(LsClientConfig {
                    address: addr,
                    csrf_token: csrf.clone(),
                    use_https,
                });
            }
        }
    }

    out
}

fn parse_log_ports(log_output: &str) -> Vec<(u16, bool)> {
    let mut ports = Vec::new();
    for line in log_output.lines() {
        let lower = line.to_ascii_lowercase();
        let mut search_from = 0usize;
        while let Some(rel) = lower[search_from..].find("listening on ") {
            let after_listening = search_from.saturating_add(rel).saturating_add(13);
            let rest = &lower[after_listening..];
            let host_len = rest.find(char::is_whitespace).unwrap_or(rest.len());
            if host_len == 0 {
                search_from = after_listening;
                continue;
            }
            let after_host = &rest[host_len..];
            let after_host_ws = after_host.trim_start_matches(char::is_whitespace);
            if after_host_ws.len() < after_host.len()
                && let Some(after_port_kw) = after_host_ws.strip_prefix("port")
            {
                let after_port_ws = after_port_kw.trim_start_matches(char::is_whitespace);
                if after_port_ws.len() < after_port_kw.len()
                    && let Some(after_at_kw) = after_port_ws.strip_prefix("at")
                {
                    let after_at_ws = after_at_kw.trim_start_matches(char::is_whitespace);
                    if after_at_ws.len() < after_at_kw.len() {
                        let digit_len = after_at_ws
                            .bytes()
                            .take_while(|b| b.is_ascii_digit())
                            .count();
                        if digit_len > 0 {
                            let digits = &after_at_ws[..digit_len];
                            let after_digits = &after_at_ws[digit_len..];
                            let after_digits_ws =
                                after_digits.trim_start_matches(char::is_whitespace);
                            if after_digits_ws.len() < after_digits.len()
                                && let Some(after_for_kw) = after_digits_ws.strip_prefix("for")
                            {
                                let after_for_ws =
                                    after_for_kw.trim_start_matches(char::is_whitespace);
                                if after_for_ws.len() < after_for_kw.len()
                                    && let Some(after_http) = after_for_ws.strip_prefix("http")
                                {
                                    let (use_https, tail) =
                                        if let Some(rest_s) = after_http.strip_prefix('s') {
                                            (true, rest_s)
                                        } else {
                                            (false, after_http)
                                        };
                                    let word_boundary_ok = tail
                                        .chars()
                                        .next()
                                        .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
                                    if word_boundary_ok && let Some(port) = parse_valid_port(digits)
                                    {
                                        ports.push((port, use_https));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            search_from = after_listening;
        }
    }
    ports
}

fn extract_ps_flags(line: &str) -> Option<(String, Option<u16>)> {
    let mut csrf: Option<String> = None;
    let mut port_flag: Option<u16> = None;
    let mut tokens = line.split_whitespace();

    while let Some(tok) = tokens.next() {
        if tok == "--csrf_token" {
            if let Some(val) = tokens.next()
                && let Ok(valid) = validate_csrf_token(val)
            {
                csrf = Some(valid);
            }
        } else if let Some(val) = tok.strip_prefix("--csrf_token=") {
            if let Ok(valid) = validate_csrf_token(val) {
                csrf = Some(valid);
            }
        } else if tok == "--https_server_port" {
            if let Some(val) = tokens.next()
                && let Some(port) = parse_valid_port(val)
            {
                port_flag = Some(port);
            }
        } else if let Some(val) = tok.strip_prefix("--https_server_port=")
            && let Some(port) = parse_valid_port(val)
        {
            port_flag = Some(port);
        }
    }

    csrf.map(|token| (token, port_flag))
}

/// Parses `lsof -nP -iTCP -sTCP:LISTEN -c language_` output into deduplicated loopback addresses.
pub fn parse_lsof_listening_ports(lsof_output: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for line in lsof_output.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        for pair in tokens.windows(2) {
            if pair[1] != "(LISTEN)" {
                continue;
            }
            let Some((host, port_str)) = pair[0].rsplit_once(':') else {
                continue;
            };
            let candidate = match host {
                "127.0.0.1" | "localhost" | "*" => format!("127.0.0.1:{port_str}"),
                "[::1]" => format!("[::1]:{port_str}"),
                _ => continue,
            };
            let Ok(addr) = validate_loopback_address(&candidate) else {
                continue;
            };
            if seen.insert(addr.clone()) {
                out.push(addr);
            }
        }
    }

    out
}

/// Orders candidate Language Server endpoints:
/// 1. Live `lsof`-confirmed HTTP(S) ports from process/log output (newest log entry first),
/// 2. Remaining process/log ports,
/// 3. Remaining live `lsof` ports paired with discovered CSRF tokens (`use_https = true`).
pub fn order_ls_candidates(
    ps_output: &str,
    log_output: &str,
    lsof_output: &str,
) -> Vec<LsClientConfig> {
    let log_configs = parse_ls_process_and_log_output(ps_output, log_output);
    let lsof_addrs = parse_lsof_listening_ports(lsof_output);
    let live_set: HashSet<&str> = lsof_addrs.iter().map(String::as_str).collect();

    let mut ordered = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    for cfg in &log_configs {
        if (live_set.is_empty() || live_set.contains(cfg.address.as_str()))
            && seen.insert((cfg.address.clone(), cfg.csrf_token.clone()))
        {
            ordered.push(cfg.clone());
        }
    }

    for cfg in &log_configs {
        if seen.insert((cfg.address.clone(), cfg.csrf_token.clone())) {
            ordered.push(cfg.clone());
        }
    }

    for line in ps_output.lines() {
        if !line.contains("language_server") {
            continue;
        }
        let Some((csrf, _)) = extract_ps_flags(line) else {
            continue;
        };
        for addr in &lsof_addrs {
            if seen.insert((addr.clone(), csrf.clone())) {
                ordered.push(LsClientConfig {
                    address: addr.clone(),
                    csrf_token: csrf.clone(),
                    use_https: true,
                });
            }
        }
    }

    ordered
}

/// Formats a `/usr/bin/curl --config -` stdin payload keeping URL, CSRF header, and JSON body out of `argv`.
pub fn build_curl_stdin_config(
    url: &str,
    csrf_token: &str,
    body_json: &str,
) -> Result<String, CoreError> {
    validate_loopback_http_url(url)?;
    let csrf = validate_csrf_token(csrf_token)?;
    validate_curl_body(body_json)?;

    Ok(format!(
        "url = \"{}\"\nheader = \"Content-Type: application/json\"\nheader = \"x-codeium-csrf-token: {}\"\ndata = \"{}\"\n",
        escape_curl_quoted(url),
        escape_curl_quoted(&csrf),
        escape_curl_quoted(body_json),
    ))
}

fn validate_loopback_http_url(url: &str) -> Result<(), CoreError> {
    if url
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '"' | '\\'))
    {
        return Err(CoreError::Ls(
            "language server URL contains disallowed characters".to_string(),
        ));
    }
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or_else(|| CoreError::Ls("language server URL must use http or https".to_string()))?;
    let authority = rest.split('/').next().unwrap_or("");
    let _ = validate_loopback_address(authority)?;
    Ok(())
}

fn validate_curl_body(body_json: &str) -> Result<(), CoreError> {
    if body_json.trim_start().starts_with('@') {
        return Err(CoreError::Ls(
            "curl request body must not start with `@`".to_string(),
        ));
    }
    if body_json
        .chars()
        .any(|c| c == '\0' || (c.is_control() && !matches!(c, '\n' | '\r' | '\t')))
    {
        return Err(CoreError::Ls(
            "curl request body contains disallowed control characters".to_string(),
        ));
    }
    Ok(())
}

fn escape_curl_quoted(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().saturating_add(16));
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out
}

fn build_curl_args(scheme: &str) -> Vec<String> {
    let mut args = vec![
        "--silent".to_string(),
        "--show-error".to_string(),
        "--max-time".to_string(),
        LS_RPC_TIMEOUT_SECS.to_string(),
        "--connect-timeout".to_string(),
        "1".to_string(),
        "--write-out".to_string(),
        "\n%{http_code}".to_string(),
        "--config".to_string(),
        "-".to_string(),
    ];
    if scheme == "https" {
        args.push("-k".to_string());
    }
    args
}

/// Clears both positive and negative Language Server discovery caches.
pub fn invalidate_ls_discovery_cache() {
    let mut cache = lock_unpoisoned(&DISCOVERY_CACHE);
    cache.last_positive_at = None;
    cache.last_empty_at = None;
    cache.configs.clear();
}

/// Discovers running local Antigravity Language Server endpoints with environment overrides and caching.
pub fn discover_language_servers() -> Vec<LsClientConfig> {
    let env_addr = std::env::var("ANTIGRAVITY_LS_ADDRESS").ok();
    let env_csrf = std::env::var("ANTIGRAVITY_CSRF_TOKEN").ok();
    discover_language_servers_with(
        env_addr.as_deref(),
        env_csrf.as_deref(),
        probe_language_servers_from_system,
    )
}

fn discover_language_servers_with<F>(
    env_addr: Option<&str>,
    env_csrf: Option<&str>,
    probe_fn: F,
) -> Vec<LsClientConfig>
where
    F: FnOnce() -> Vec<LsClientConfig>,
{
    if let (Some(addr_raw), Some(csrf_raw)) = (
        env_addr.map(str::trim).filter(|s| !s.is_empty()),
        env_csrf.map(str::trim).filter(|s| !s.is_empty()),
    ) {
        return match (
            validate_loopback_address(addr_raw),
            validate_csrf_token(csrf_raw),
        ) {
            (Ok(address), Ok(csrf_token)) => vec![LsClientConfig {
                address,
                csrf_token,
                use_https: false,
            }],
            _ => Vec::new(),
        };
    }

    let positive_ttl =
        Duration::from_millis(u64::try_from(LS_POSITIVE_CACHE_TTL_MS).unwrap_or(8_000));
    let negative_ttl =
        Duration::from_millis(u64::try_from(LS_NEGATIVE_CACHE_TTL_MS).unwrap_or(10_000));

    {
        let cache = lock_unpoisoned(&DISCOVERY_CACHE);
        if !cache.configs.is_empty()
            && cache
                .last_positive_at
                .is_some_and(|t| t.elapsed() < positive_ttl)
        {
            return cache.configs.clone();
        }
        if cache
            .last_empty_at
            .is_some_and(|t| t.elapsed() < negative_ttl)
        {
            return Vec::new();
        }
    }

    let configs = probe_fn();

    let mut cache = lock_unpoisoned(&DISCOVERY_CACHE);
    if configs.is_empty() {
        cache.last_empty_at = Some(Instant::now());
        cache.last_positive_at = None;
        cache.configs.clear();
    } else {
        cache.last_empty_at = None;
        cache.last_positive_at = Some(Instant::now());
        cache.configs = configs.clone();
    }
    configs
}

fn probe_language_servers_from_system() -> Vec<LsClientConfig> {
    let timeout = Duration::from_millis(LS_DISCOVERY_TIMEOUT_MS);
    let ps_output =
        run_command_with_timeout("ps", &["ax", "-o", "command="], timeout).unwrap_or_default();

    if ps_output.trim().is_empty() {
        return Vec::new();
    }

    let mut log_content = String::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for rel in LS_LOG_RELATIVE_PATHS {
            if let Some(tail) = read_log_tail(&home.join(rel), LS_MAX_LOG_TAIL_BYTES) {
                log_content.push('\n');
                log_content.push_str(&tail);
            }
        }
    }
    let lsof_output = run_command_with_timeout(
        "lsof",
        &["-nP", "-iTCP", "-sTCP:LISTEN", "-c", "language_"],
        timeout,
    )
    .unwrap_or_default();
    order_ls_candidates(&ps_output, &log_content, &lsof_output)
}

fn read_log_tail(path: &Path, max_bytes: usize) -> Option<String> {
    let mut file = File::open(path).ok()?;
    if max_bytes > 0
        && let Ok(meta) = file.metadata()
    {
        let len = meta.len();
        let cap = max_bytes as u64;
        if len > cap {
            let _ = file.seek(SeekFrom::Start(len.saturating_sub(cap)));
        }
    }
    let mut buf = Vec::new();
    file.take(max_bytes as u64).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn run_command_with_timeout(program: &str, args: &[&str], timeout: Duration) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;

    let mut stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    });

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let output = reader.join().ok()?;
                return status.success().then_some(output);
            }
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    return None;
                }
                let remaining = deadline.saturating_duration_since(now);
                thread::sleep(remaining.min(COMMAND_POLL_INTERVAL));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    }
}

/// Cancels a cascade across candidate Language Server endpoints using an injectable RPC caller.
pub fn cancel_cascade_with_rpc<F>(
    conversation_id: &str,
    servers: &[LsClientConfig],
    mut call_rpc: F,
) -> Result<LsCancelOutcome, CoreError>
where
    F: FnMut(&LsClientConfig, &str, &Value) -> Result<Value, CoreError>,
{
    let id = validate_cancel_cascade_id(conversation_id)?;
    if servers.is_empty() {
        return Err(CoreError::Ls(
            "no running Antigravity Language Server found".to_string(),
        ));
    }

    let mut last_err: Option<CoreError> = None;
    for srv in servers {
        if call_rpc(srv, "CancelCascadeInvocation", &json!({ "cascadeId": id })).is_ok() {
            return Ok(LsCancelOutcome::CancelledViaInvocation {
                address: srv.address.clone(),
            });
        }

        let traj_val = match call_rpc(srv, "GetCascadeTrajectory", &json!({ "cascadeId": id })) {
            Ok(val) => val,
            Err(err) => {
                last_err = Some(err);
                continue;
            }
        };

        let num_total_steps = traj_val
            .get("numTotalSteps")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0);
        let mut steps = traj_val
            .get("trajectory")
            .and_then(|t| t.get("steps"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        let mut pages = 0usize;
        let mut page_err: Option<CoreError> = None;
        while steps.len() < num_total_steps && pages < LS_MAX_TRAJECTORY_PAGES {
            pages = pages.saturating_add(1);
            match call_rpc(
                srv,
                "GetCascadeTrajectorySteps",
                &json!({
                    "cascadeId": id,
                    "stepOffset": steps.len(),
                }),
            ) {
                Ok(page_val) => {
                    let page_steps = page_val
                        .get("steps")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    if page_steps.is_empty() {
                        break;
                    }
                    steps.extend(page_steps);
                }
                Err(err) => {
                    page_err = Some(err);
                    break;
                }
            }
        }
        if let Some(err) = page_err {
            last_err = Some(err);
            continue;
        }

        let mut indices: Vec<usize> = steps
            .iter()
            .enumerate()
            .filter_map(|(idx, step)| {
                let status = step.get("status").and_then(Value::as_str).unwrap_or("");
                matches!(
                    status,
                    "CORTEX_STEP_STATUS_RUNNING"
                        | "CORTEX_STEP_STATUS_WAITING"
                        | "CORTEX_STEP_STATUS_PENDING"
                )
                .then_some(idx)
            })
            .collect();
        if indices.is_empty() && !steps.is_empty() {
            indices.push(steps.len().saturating_sub(1));
        }
        if indices.is_empty() {
            last_err = Some(CoreError::Ls(format!(
                "no cancellable steps found for cascade {id}"
            )));
            continue;
        }

        match call_rpc(
            srv,
            "CancelCascadeSteps",
            &json!({
                "cascadeId": id,
                "stepIndices": indices,
            }),
        ) {
            Ok(_) => {
                return Ok(LsCancelOutcome::CancelledViaSteps {
                    address: srv.address.clone(),
                    step_count: indices.len(),
                });
            }
            Err(err) => {
                last_err = Some(err);
            }
        }
    }

    Err(last_err.unwrap_or_else(|| {
        CoreError::Ls(format!("failed to cancel cascade {id} via Language Server"))
    }))
}

fn validate_cancel_cascade_id(conversation_id: &str) -> Result<&str, CoreError> {
    let id = conversation_id.trim();
    if id.is_empty() || id.starts_with("agy-") {
        return Err(CoreError::Ls(format!(
            "invalid conversation ID for cancel: {conversation_id:?}"
        )));
    }
    Ok(id)
}

/// Discovers running Antigravity Language Servers on macOS and cancels `conversation_id`.
pub fn cancel_cascade_direct(conversation_id: &str) -> Result<LsCancelOutcome, CoreError> {
    let _ = validate_cancel_cascade_id(conversation_id)?;
    let servers = discover_language_servers();
    cancel_cascade_with_rpc(conversation_id, &servers, call_ls_rpc_curl)
}

fn call_ls_rpc_curl(
    cfg: &LsClientConfig,
    method: &str,
    payload: &Value,
) -> Result<Value, CoreError> {
    call_ls_rpc_with_runner(cfg, method, payload, run_curl_with_stdin)
}

fn call_ls_rpc_with_runner<F>(
    cfg: &LsClientConfig,
    method: &str,
    payload: &Value,
    mut run_curl: F,
) -> Result<Value, CoreError>
where
    F: FnMut(&[String], &str) -> Result<CurlRunOutput, CoreError>,
{
    if !ALLOWED_LS_RPC_METHODS.contains(&method) {
        return Err(CoreError::Ls(format!(
            "disallowed LS RPC method `{method}`"
        )));
    }
    let address = validate_loopback_address(&cfg.address)?;
    let csrf_token = validate_csrf_token(&cfg.csrf_token)?;
    let body_json = serde_json::to_string(payload)
        .map_err(|err| CoreError::Ls(format!("failed to encode LS RPC payload: {err}")))?;

    let schemes = if cfg.use_https {
        ["https", "http"]
    } else {
        ["http", "https"]
    };

    let mut had_http_response = false;
    let mut last_err: Option<CoreError> = None;

    for scheme in schemes {
        let url =
            format!("{scheme}://{address}/exa.language_server_pb.LanguageServerService/{method}");
        let config_stdin = build_curl_stdin_config(&url, &csrf_token, &body_json)?;
        let args = build_curl_args(scheme);
        let run = run_curl(&args, &config_stdin)?;

        let trimmed = run.stdout.trim_end_matches(['\r', '\n']);
        let (resp_body, status_str) = trimmed
            .rsplit_once('\n')
            .map_or(("", trimmed), |(body, code)| (body, code));
        let http_status: u16 = status_str.trim().parse().unwrap_or(0);

        if (100..=599).contains(&http_status) {
            had_http_response = true;
            if (200..300).contains(&http_status) {
                let body_trimmed = resp_body.trim();
                if body_trimmed.is_empty() {
                    return Ok(json!({}));
                }
                return serde_json::from_str::<Value>(body_trimmed)
                    .map_err(|err| CoreError::Ls(format!("LS RPC {method} decode error: {err}")));
            }
            last_err = Some(CoreError::Ls(format!(
                "LS RPC {method} status {http_status}: {}",
                resp_body.trim()
            )));
            if scheme == "https" {
                break;
            }
            continue;
        }
        let err_detail = run.stderr.trim();
        let transport_msg = if run.timed_out {
            format!("LS RPC {method} timed out")
        } else if err_detail.is_empty() {
            format!("LS RPC {method} failed (curl exit {:?})", run.exit_code)
        } else {
            format!("LS RPC {method} failed: {err_detail}")
        };
        last_err = Some(match last_err {
            Some(CoreError::Ls(prev)) if had_http_response => {
                CoreError::Ls(format!("{prev}; fallback {scheme} failed: {transport_msg}"))
            }
            _ => CoreError::Ls(transport_msg),
        });
    }

    if !had_http_response {
        invalidate_ls_discovery_cache();
    }

    Err(last_err.unwrap_or_else(|| CoreError::Ls("no language server reachable".to_string())))
}

struct CurlRunOutput {
    stdout: String,
    stderr: String,
    exit_code: Option<i32>,
    timed_out: bool,
}

fn run_curl_with_stdin(args: &[String], stdin_payload: &str) -> Result<CurlRunOutput, CoreError> {
    let mut child = Command::new(CURL_BINARY_PATH)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| CoreError::Ls(format!("failed to spawn `{CURL_BINARY_PATH}`: {err}")))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| CoreError::Ls("missing piped stdin for curl".to_string()))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| CoreError::Ls("missing piped stdout for curl".to_string()))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| CoreError::Ls("missing piped stderr for curl".to_string()))?;

    let payload_bytes = stdin_payload.as_bytes().to_vec();
    let writer_handle = thread::spawn(move || {
        let _ = stdin.write_all(&payload_bytes);
        let _ = stdin.flush();
    });
    let stdout_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    });
    let stderr_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    });

    let deadline = Instant::now() + Duration::from_secs(LS_RPC_TIMEOUT_SECS.saturating_add(1));
    let mut timed_out = false;
    let mut exit_code = None;

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_code = status.code();
                break;
            }
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                let remaining = deadline.saturating_duration_since(now);
                thread::sleep(remaining.min(COMMAND_POLL_INTERVAL));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = writer_handle.join();
                let _ = stdout_handle.join();
                let _ = stderr_handle.join();
                return Err(CoreError::Ls(format!(
                    "failed waiting on `{CURL_BINARY_PATH}`: {err}"
                )));
            }
        }
    }

    let _ = writer_handle.join();
    let stdout_str = stdout_handle.join().unwrap_or_default();
    let stderr_str = stderr_handle.join().unwrap_or_default();

    Ok(CurlRunOutput {
        stdout: stdout_str,
        stderr: stderr_str,
        exit_code,
        timed_out,
    })
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use serde_json::{Value, json};

    use super::*;
    use crate::models::CoreError;

    #[test]
    fn validate_loopback_and_csrf_rejects_ssrf_and_header_injection() {
        assert_eq!(
            validate_loopback_address("127.0.0.1:42000").expect("ipv4 loopback"),
            "127.0.0.1:42000"
        );
        assert_eq!(
            validate_loopback_address("  localhost:8443  ").expect("localhost"),
            "localhost:8443"
        );
        assert_eq!(
            validate_loopback_address("[::1]:9000").expect("ipv6 loopback"),
            "[::1]:9000"
        );

        let bad_addrs = [
            "",
            "   ",
            "192.168.1.10:80",
            "example.com:443",
            "127.0.0.1:0",
            "127.0.0.1:65536",
            "127.0.0.1",
            "127.0.0.1:80@evil.com",
            "http://127.0.0.1:8080",
            "127.0.0.1:8080/path",
            "127.0.0.1:8080?x=1",
            "127.0.0.1:8080#frag",
            "127.0.0.1:8080\r",
            "127.0.0.1:8080\n",
            "127.0.0.1:8080\0",
            "127.0.0.1: 8080",
        ];
        for raw in bad_addrs {
            assert!(
                matches!(validate_loopback_address(raw), Err(CoreError::Ls(_))),
                "expected validate_loopback_address({raw:?}) to fail"
            );
        }

        assert_eq!(
            validate_csrf_token("secret-csrf-123").expect("valid csrf"),
            "secret-csrf-123"
        );
        assert_eq!(
            validate_csrf_token("  tok_abc-99  ").expect("trimmed csrf"),
            "tok_abc-99"
        );

        let bad_csrfs = [
            "", "   ", "tok\ren", "tok\nen", "tok\"en", "tok\0en", "tok en",
        ];
        for raw in bad_csrfs {
            assert!(
                matches!(validate_csrf_token(raw), Err(CoreError::Ls(_))),
                "expected validate_csrf_token({raw:?}) to fail"
            );
        }
    }

    #[test]
    fn order_ls_candidates_prefers_live_lsof_log_ports_newest_first_then_fallback() {
        let ps_output = concat!(
            "/usr/bin/python3 helper.py\n",
            "/Applications/Antigravity.app/Contents/Resources/bin/language_server --standalone --https_server_port 0 --csrf_token csrf-live-1 --lsp_port 50001\n",
        );
        let log_output = concat!(
            "I1215 09:00:00 server.go:1] Language server listening on random port at 51000 for HTTP (gRPC)\n",
            "I1215 09:05:00 server.go:1] Language server listening on random port at 52000 for HTTPS (gRPC)\n",
            "I1215 09:10:00 server.go:1] Language server listening on random port at 53000 for HTTPS (gRPC)\n",
            "I1215 09:11:00 server.go:1] listening on random port at 0 for HTTP\n",
            "I1215 09:12:00 server.go:1] listening on random port at 59999 for HTTP2\n",
        );
        let lsof_output = concat!(
            "COMMAND     PID USER FD TYPE DEVICE SIZE/OFF NODE NAME\n",
            "language_   100 dev  10u IPv4 0x1    0t0      TCP 127.0.0.1:50001 (LISTEN)\n",
            "language_   100 dev  11u IPv4 0x2    0t0      TCP 127.0.0.1:52000 (LISTEN)\n",
            "language_   100 dev  12u IPv4 0x3    0t0      TCP localhost:53000 (LISTEN)\n",
            "language_   100 dev  13u IPv4 0x4    0t0      TCP *:54000 (LISTEN)\n",
            "language_   100 dev  14u IPv4 0x5    0t0      TCP 192.168.1.5:55000 (LISTEN)\n",
        );

        let lsof_ports = parse_lsof_listening_ports(lsof_output);
        assert_eq!(
            lsof_ports,
            vec![
                "127.0.0.1:50001".to_string(),
                "127.0.0.1:52000".to_string(),
                "127.0.0.1:53000".to_string(),
                "127.0.0.1:54000".to_string(),
            ]
        );

        let ordered = order_ls_candidates(ps_output, log_output, lsof_output);
        assert_eq!(
            ordered,
            vec![
                LsClientConfig {
                    address: "127.0.0.1:53000".to_string(),
                    csrf_token: "csrf-live-1".to_string(),
                    use_https: true,
                },
                LsClientConfig {
                    address: "127.0.0.1:52000".to_string(),
                    csrf_token: "csrf-live-1".to_string(),
                    use_https: true,
                },
                LsClientConfig {
                    address: "127.0.0.1:51000".to_string(),
                    csrf_token: "csrf-live-1".to_string(),
                    use_https: false,
                },
                LsClientConfig {
                    address: "127.0.0.1:50001".to_string(),
                    csrf_token: "csrf-live-1".to_string(),
                    use_https: true,
                },
                LsClientConfig {
                    address: "127.0.0.1:54000".to_string(),
                    csrf_token: "csrf-live-1".to_string(),
                    use_https: true,
                },
            ]
        );

        // Explicit --https_server_port (non-zero) precedes log entries.
        let explicit_ps = "/Applications/Antigravity.app/language_server --https_server_port 44444 --csrf_token tok-2\n";
        let explicit_parsed = parse_ls_process_and_log_output(explicit_ps, log_output);
        assert_eq!(explicit_parsed[0].address, "127.0.0.1:44444");
        assert!(explicit_parsed[0].use_https);
    }

    #[test]
    fn build_curl_stdin_config_escapes_body_and_keeps_csrf_out_of_argv() {
        let url = "https://127.0.0.1:42000/exa.language_server_pb.LanguageServerService/CancelCascadeInvocation";
        let csrf = "tok-secret-123";
        let body = r#"{"cascadeId":"c-1","note":"a\"b\\c"}"#;

        let cfg = build_curl_stdin_config(url, csrf, body).expect("valid curl stdin config");
        assert!(cfg.contains(&format!(r#"url = "{url}""#)));
        assert!(cfg.contains(r#"header = "Content-Type: application/json""#));
        assert!(cfg.contains(r#"header = "x-codeium-csrf-token: tok-secret-123""#));
        assert!(cfg.contains(r#"data = "{\"cascadeId\":\"c-1\",\"note\":\"a\\\"b\\\\c\"}""#));

        let argv_http = build_curl_args("http");
        let argv_https = build_curl_args("https");
        assert!(!argv_http.iter().any(|a| a == "-k"));
        assert!(argv_https.iter().any(|a| a == "-k"));
        for argv in [&argv_http, &argv_https] {
            assert!(argv.windows(2).any(|w| w == ["--config", "-"]));
            assert!(
                !argv.iter().any(|a| a.contains(csrf)
                    || a.contains("127.0.0.1")
                    || a.contains("cascadeId"))
            );
        }

        assert!(matches!(
            build_curl_stdin_config(
                "https://example.com:443/CancelCascadeInvocation",
                csrf,
                "{}"
            ),
            Err(CoreError::Ls(_))
        ));
        assert!(matches!(
            build_curl_stdin_config(url, "bad\"csrf", "{}"),
            Err(CoreError::Ls(_))
        ));
        assert!(matches!(
            build_curl_stdin_config(url, csrf, "@/etc/passwd"),
            Err(CoreError::Ls(_))
        ));
        assert!(matches!(
            build_curl_stdin_config(url, csrf, "{\"a\":\"\0\"}"),
            Err(CoreError::Ls(_))
        ));
    }

    #[test]
    fn cancel_cascade_with_rpc_tries_invocation_then_paged_steps_and_rejects_invalid_ids() {
        let servers = vec![LsClientConfig {
            address: "127.0.0.1:42000".to_string(),
            csrf_token: "tok-1".to_string(),
            use_https: false,
        }];

        // Invalid / temporary IDs must reject without calling RPC.
        let mut called = 0usize;
        for invalid in ["", "   ", "agy-123"] {
            let res = cancel_cascade_with_rpc(invalid, &servers, |_, _, _| {
                called += 1;
                Ok(json!({}))
            });
            assert!(matches!(res, Err(CoreError::Ls(_))));
        }
        assert_eq!(called, 0);

        assert!(matches!(
            cancel_cascade_with_rpc("conv-1", &[], |_, _, _| Ok(json!({}))),
            Err(CoreError::Ls(_))
        ));

        // 1. CancelCascadeInvocation succeeds directly.
        let mut seen_methods = Vec::new();
        let outcome = cancel_cascade_with_rpc("conv-1", &servers, |_, method, payload| {
            seen_methods.push((method.to_string(), payload.clone()));
            Ok(json!({}))
        })
        .expect("invocation cancel succeeds");
        assert_eq!(
            outcome,
            LsCancelOutcome::CancelledViaInvocation {
                address: "127.0.0.1:42000".to_string()
            }
        );
        assert_eq!(
            seen_methods,
            vec![(
                "CancelCascadeInvocation".to_string(),
                json!({ "cascadeId": "conv-1" })
            )]
        );

        // 2. CancelCascadeInvocation fails -> paged GetCascadeTrajectory + GetCascadeTrajectorySteps -> CancelCascadeSteps for active steps.
        let mut fallback_calls = Vec::new();
        let outcome = cancel_cascade_with_rpc("conv-2", &servers, |_, method, payload| {
            fallback_calls.push((method.to_string(), payload.clone()));
            match method {
                "CancelCascadeInvocation" => Err(CoreError::Ls("status 404".to_string())),
                "GetCascadeTrajectory" => Ok(json!({
                    "numTotalSteps": 4,
                    "trajectory": {
                        "trajectoryId": "traj-2",
                        "steps": [
                            { "status": "CORTEX_STEP_STATUS_DONE" },
                            { "status": "CORTEX_STEP_STATUS_DONE" }
                        ]
                    }
                })),
                "GetCascadeTrajectorySteps" => match payload["stepOffset"].as_u64() {
                    Some(2) => Ok(json!({ "steps": [{ "status": "CORTEX_STEP_STATUS_RUNNING" }] })),
                    Some(3) => Ok(json!({ "steps": [{ "status": "CORTEX_STEP_STATUS_WAITING" }] })),
                    other => panic!("unexpected stepOffset {other:?}"),
                },
                "CancelCascadeSteps" => Ok(json!({})),
                other => panic!("unexpected method {other}"),
            }
        })
        .expect("fallback steps cancel succeeds");
        assert_eq!(
            outcome,
            LsCancelOutcome::CancelledViaSteps {
                address: "127.0.0.1:42000".to_string(),
                step_count: 2,
            }
        );
        assert_eq!(
            fallback_calls.last(),
            Some(&(
                "CancelCascadeSteps".to_string(),
                json!({ "cascadeId": "conv-2", "stepIndices": [2, 3] })
            ))
        );

        // 3. When no active steps exist, falls back to [last] step.
        let mut last_indices: Option<Value> = None;
        let outcome =
            cancel_cascade_with_rpc("conv-done", &servers, |_, method, payload| match method {
                "CancelCascadeInvocation" => Err(CoreError::Ls("unsupported".to_string())),
                "GetCascadeTrajectory" => Ok(json!({
                    "numTotalSteps": 2,
                    "trajectory": {
                        "steps": [
                            { "status": "CORTEX_STEP_STATUS_DONE" },
                            { "status": "CORTEX_STEP_STATUS_DONE" }
                        ]
                    }
                })),
                "CancelCascadeSteps" => {
                    last_indices = Some(payload["stepIndices"].clone());
                    Ok(json!({}))
                }
                other => panic!("unexpected method {other}"),
            })
            .expect("fallback to last step succeeds");
        assert_eq!(
            outcome,
            LsCancelOutcome::CancelledViaSteps {
                address: "127.0.0.1:42000".to_string(),
                step_count: 1,
            }
        );
        assert_eq!(last_indices, Some(json!([1])));

        // 4. Empty trajectory -> CancelCascadeSteps is NOT called.
        let mut cancel_steps_called = false;
        let empty_res =
            cancel_cascade_with_rpc("conv-empty", &servers, |_, method, _| match method {
                "CancelCascadeInvocation" => Err(CoreError::Ls("unsupported".to_string())),
                "GetCascadeTrajectory" => Ok(json!({
                    "numTotalSteps": 0,
                    "trajectory": { "steps": [] }
                })),
                "CancelCascadeSteps" => {
                    cancel_steps_called = true;
                    Ok(json!({}))
                }
                other => panic!("unexpected method {other}"),
            });
        assert!(matches!(empty_res, Err(CoreError::Ls(_))));
        assert!(!cancel_steps_called);

        // 5. Pagination stops at LS_MAX_TRAJECTORY_PAGES even if numTotalSteps is huge.
        let mut pages_fetched = 0usize;
        let mut cancelled_indices: Vec<usize> = Vec::new();
        let capped_res =
            cancel_cascade_with_rpc("conv-huge", &servers, |_, method, payload| match method {
                "CancelCascadeInvocation" => Err(CoreError::Ls("unsupported".to_string())),
                "GetCascadeTrajectory" => Ok(json!({
                    "numTotalSteps": 9999,
                    "trajectory": { "steps": [{ "status": "CORTEX_STEP_STATUS_DONE" }] }
                })),
                "GetCascadeTrajectorySteps" => {
                    pages_fetched += 1;
                    Ok(json!({ "steps": [{ "status": "CORTEX_STEP_STATUS_PENDING" }] }))
                }
                "CancelCascadeSteps" => {
                    cancelled_indices = payload["stepIndices"]
                        .as_array()
                        .expect("stepIndices array")
                        .iter()
                        .map(|v| usize::try_from(v.as_u64().expect("index")).expect("usize"))
                        .collect();
                    Ok(json!({}))
                }
                other => panic!("unexpected method {other}"),
            })
            .expect("capped pagination succeeds");
        assert_eq!(pages_fetched, LS_MAX_TRAJECTORY_PAGES);
        assert_eq!(cancelled_indices.len(), LS_MAX_TRAJECTORY_PAGES);
        assert_eq!(
            capped_res,
            LsCancelOutcome::CancelledViaSteps {
                address: "127.0.0.1:42000".to_string(),
                step_count: LS_MAX_TRAJECTORY_PAGES,
            }
        );
    }

    fn accept_with_timeout(
        listener: &TcpListener,
        timeout: std::time::Duration,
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
                            "timed out waiting for curl loopback connection",
                        ));
                    }
                    thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(err) => return Err(err),
            }
        }
    }

    fn read_http_request(stream: &mut std::net::TcpStream) -> String {
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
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
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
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
        String::from_utf8_lossy(&req_buf).to_string()
    }

    #[test]
    fn curl_rpc_posts_loopback_with_stdin_config_and_parses_response() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr").to_string();

        let srv = thread::spawn(move || {
            for expected_method in ["CancelCascadeInvocation", "GetCascadeTrajectory"] {
                let mut stream = accept_with_timeout(&listener, std::time::Duration::from_secs(5))
                    .expect("accept curl within 5s");
                let req = read_http_request(&mut stream);
                assert!(req.starts_with(&format!(
                    "POST /exa.language_server_pb.LanguageServerService/{expected_method} HTTP/"
                )));
                assert!(
                    req.to_ascii_lowercase()
                        .contains("x-codeium-csrf-token: curl-tok-99")
                );
                assert!(req.contains(r#""cascadeId":"conv-curl-1""#));

                let body = r#"{"ok":true,"from":"mock-ls"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(resp.as_bytes()).expect("write http resp");
                stream.flush().expect("flush");
            }
        });

        let servers = vec![LsClientConfig {
            address: addr.clone(),
            csrf_token: "curl-tok-99".to_string(),
            use_https: false,
        }];
        let outcome = cancel_cascade_with_rpc("conv-curl-1", &servers, call_ls_rpc_curl)
            .expect("curl loopback cancel succeeds");
        assert_eq!(
            outcome,
            LsCancelOutcome::CancelledViaInvocation { address: addr }
        );

        let parsed = call_ls_rpc_curl(
            &servers[0],
            "GetCascadeTrajectory",
            &json!({ "cascadeId": "conv-curl-1" }),
        )
        .expect("curl loopback json decode succeeds");
        assert_eq!(parsed, json!({ "ok": true, "from": "mock-ls" }));

        srv.join().expect("server thread");
    }

    #[test]
    fn multi_process_ls_discovery_preserves_every_address_token_pair_and_ipv6_lsof() {
        let ps_output = concat!(
            "/Applications/Antigravity.app/language_server --https_server_port 0 --csrf_token csrf-proc-1\n",
            "/Applications/Antigravity IDE.app/language_server --https_server_port 44002 --csrf_token csrf-proc-2\n",
        );
        let log_output = "Language server listening on random port at 53000 for HTTPS (gRPC)\n";
        let lsof_output = concat!(
            "language_   100 dev  10u IPv4 0x1 0t0 TCP 127.0.0.1:53000 (LISTEN)\n",
            "language_   101 dev  11u IPv6 0x2 0t0 TCP [::1]:56000 (LISTEN)\n",
            "language_   101 dev  12u IPv6 0x3 0t0 TCP [::1]:0 (LISTEN)\n",
            "language_   101 dev  13u IPv6 0x4 0t0 TCP [fe80::1]:57000 (LISTEN)\n",
        );

        let lsof_ports = parse_lsof_listening_ports(lsof_output);
        assert_eq!(
            lsof_ports,
            vec!["127.0.0.1:53000".to_string(), "[::1]:56000".to_string()]
        );

        let parsed = parse_ls_process_and_log_output(ps_output, log_output);
        assert_eq!(
            parsed,
            vec![
                LsClientConfig {
                    address: "127.0.0.1:53000".to_string(),
                    csrf_token: "csrf-proc-1".to_string(),
                    use_https: true,
                },
                LsClientConfig {
                    address: "127.0.0.1:44002".to_string(),
                    csrf_token: "csrf-proc-2".to_string(),
                    use_https: true,
                },
                LsClientConfig {
                    address: "127.0.0.1:53000".to_string(),
                    csrf_token: "csrf-proc-2".to_string(),
                    use_https: true,
                },
            ]
        );

        let ordered = order_ls_candidates(ps_output, log_output, lsof_output);
        assert_eq!(
            ordered,
            vec![
                LsClientConfig {
                    address: "127.0.0.1:53000".to_string(),
                    csrf_token: "csrf-proc-1".to_string(),
                    use_https: true,
                },
                LsClientConfig {
                    address: "127.0.0.1:53000".to_string(),
                    csrf_token: "csrf-proc-2".to_string(),
                    use_https: true,
                },
                LsClientConfig {
                    address: "127.0.0.1:44002".to_string(),
                    csrf_token: "csrf-proc-2".to_string(),
                    use_https: true,
                },
                LsClientConfig {
                    address: "[::1]:56000".to_string(),
                    csrf_token: "csrf-proc-1".to_string(),
                    use_https: true,
                },
                LsClientConfig {
                    address: "[::1]:56000".to_string(),
                    csrf_token: "csrf-proc-2".to_string(),
                    use_https: true,
                },
            ]
        );
    }

    #[test]
    fn env_override_fail_closed_short_circuit_https_http_and_cache_invalidation() {
        // 1. Env override: valid loopback returns immediately; non-loopback or bad CSRF fails closed.
        assert_eq!(
            discover_language_servers_with(
                Some("  127.0.0.1:49999  "),
                Some("  tok-env-1  "),
                || panic!("env override must not probe"),
            ),
            vec![LsClientConfig {
                address: "127.0.0.1:49999".to_string(),
                csrf_token: "tok-env-1".to_string(),
                use_https: false,
            }]
        );
        assert!(
            discover_language_servers_with(Some("192.168.1.50:8080"), Some("tok-env-1"), || {
                panic!("invalid env address must fail closed without probing")
            })
            .is_empty()
        );
        assert!(
            discover_language_servers_with(Some("127.0.0.1:49999"), Some("bad\"tok"), || {
                panic!("invalid env csrf must fail closed without probing")
            })
            .is_empty()
        );
        assert!(
            discover_language_servers_with(Some("localhost:0"), Some("tok-env-1"), || {
                panic!("zero env port must fail closed without probing")
            })
            .is_empty()
        );

        // 2. HTTPS HTTP-status response (e.g. 404) short-circuits without falling back to plain HTTP
        //    and preserves positive discovery cache (`had_http_response == true`).
        invalidate_ls_discovery_cache();
        let mut probe_calls = 0usize;
        let cached = discover_language_servers_with(None, None, || {
            probe_calls += 1;
            vec![LsClientConfig {
                address: "127.0.0.1:42000".to_string(),
                csrf_token: "tok-cache".to_string(),
                use_https: true,
            }]
        });
        assert_eq!(cached.len(), 1);
        assert_eq!(probe_calls, 1);

        let mut scheme_attempts = Vec::new();
        let https_err = call_ls_rpc_with_runner(
            &cached[0],
            "CancelCascadeInvocation",
            &json!({ "cascadeId": "conv-404" }),
            |args, stdin| {
                scheme_attempts.push((args.iter().any(|a| a == "-k"), stdin.to_string()));
                Ok(CurlRunOutput {
                    stdout: "cascade missing\n404\n".to_string(),
                    stderr: String::new(),
                    exit_code: Some(0),
                    timed_out: false,
                })
            },
        )
        .expect_err("HTTP 404 should return Ls error");
        assert_eq!(scheme_attempts.len(), 1);
        assert!(scheme_attempts[0].0, "first attempt must be https (-k)");
        assert!(
            https_err
                .to_string()
                .contains("LS RPC CancelCascadeInvocation status 404: cascade missing")
        );

        // Positive cache stays valid after an HTTP response (probe_calls still 1).
        let still_cached = discover_language_servers_with(None, None, || {
            probe_calls += 1;
            Vec::new()
        });
        assert_eq!(still_cached.len(), 1);
        assert_eq!(probe_calls, 1);

        // 3. When no HTTP status is received on any scheme (!had_http_response),
        //    `call_ls_rpc_curl` invalidates the discovery cache.
        let closed_listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
        let closed_addr = closed_listener
            .local_addr()
            .expect("local addr")
            .to_string();
        drop(closed_listener);
        let unreachable_cfg = LsClientConfig {
            address: closed_addr,
            csrf_token: "tok-cache".to_string(),
            use_https: true,
        };
        let transport_err = call_ls_rpc_curl(
            &unreachable_cfg,
            "CancelCascadeInvocation",
            &json!({ "cascadeId": "conv-unreachable" }),
        )
        .expect_err("closed loopback port should fail");
        assert!(matches!(transport_err, CoreError::Ls(_)));

        let refreshed = discover_language_servers_with(None, None, || {
            probe_calls += 1;
            vec![LsClientConfig {
                address: "127.0.0.1:42001".to_string(),
                csrf_token: "tok-refreshed".to_string(),
                use_https: true,
            }]
        });
        assert_eq!(probe_calls, 2);
        assert_eq!(refreshed[0].address, "127.0.0.1:42001");
        invalidate_ls_discovery_cache();
    }

    #[test]
    fn http_non_2xx_falls_back_to_https_and_preserves_prior_http_error_on_transport_fail() {
        let env_cfg = LsClientConfig {
            address: "127.0.0.1:42000".to_string(),
            csrf_token: "tok-env".to_string(),
            use_https: false,
        };

        // 1. Plain HTTP receiving HTTP 400 (e.g. TLS-only server rejecting plain HTTP) falls back to HTTPS and succeeds.
        let mut attempts = Vec::new();
        let ok_val = call_ls_rpc_with_runner(
            &env_cfg,
            "CancelCascadeInvocation",
            &json!({ "cascadeId": "conv-https-fallback" }),
            |args, stdin| {
                let is_https = args.iter().any(|a| a == "-k");
                attempts.push((is_https, stdin.to_string()));
                if !is_https {
                    Ok(CurlRunOutput {
                        stdout: "Client sent an HTTP request to an HTTPS server.\n400\n"
                            .to_string(),
                        stderr: String::new(),
                        exit_code: Some(0),
                        timed_out: false,
                    })
                } else {
                    Ok(CurlRunOutput {
                        stdout: "{\"ok\":true}\n200\n".to_string(),
                        stderr: String::new(),
                        exit_code: Some(0),
                        timed_out: false,
                    })
                }
            },
        )
        .expect("http 400 should fall back to https 200");
        assert_eq!(attempts.len(), 2);
        assert!(!attempts[0].0, "first attempt must be plain http");
        assert!(attempts[1].0, "second attempt must be https (-k)");
        assert!(attempts[0].1.contains("http://127.0.0.1:42000/"));
        assert!(attempts[1].1.contains("https://127.0.0.1:42000/"));
        assert_eq!(ok_val, json!({ "ok": true }));

        // 2. If plain HTTP returned an HTTP status (e.g. 404) and HTTPS fallback fails at transport level,
        //    the prior informative HTTP error is preserved alongside the fallback failure detail.
        let mut fallback_attempts = 0usize;
        let combined_err = call_ls_rpc_with_runner(
            &env_cfg,
            "CancelCascadeInvocation",
            &json!({ "cascadeId": "conv-404-http" }),
            |args, _| {
                fallback_attempts += 1;
                if !args.iter().any(|a| a == "-k") {
                    Ok(CurlRunOutput {
                        stdout: "cascade missing\n404\n".to_string(),
                        stderr: String::new(),
                        exit_code: Some(0),
                        timed_out: false,
                    })
                } else {
                    Ok(CurlRunOutput {
                        stdout: String::new(),
                        stderr: "curl: (35) TLS handshake failed".to_string(),
                        exit_code: Some(35),
                        timed_out: false,
                    })
                }
            },
        )
        .expect_err("both schemes failing should error");
        assert_eq!(fallback_attempts, 2);
        let msg = combined_err.to_string();
        assert!(
            msg.contains("LS RPC CancelCascadeInvocation status 404: cascade missing"),
            "unexpected error message: {msg}"
        );
        assert!(
            msg.contains("fallback https failed"),
            "expected fallback detail in message: {msg}"
        );
    }
}
