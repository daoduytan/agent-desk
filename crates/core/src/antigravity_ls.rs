use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::acp::PendingPermissionInfo;
use crate::models::CoreError;
use crate::questions::{AskQuestionAnswer, AskQuestionItem, parse_ask_question_items};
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

/// Tail step window inspected when polling or resolving waiting LS interactions.
pub const LS_TAIL_WINDOW: usize = 25;

/// Maximum pagination requests performed when loading a trajectory tail window.
pub const LS_TAIL_MAX_PAGES: usize = 10;

/// Cache TTL (in milliseconds) for `inspect_waiting_interaction_direct`.
pub const LS_WAITING_CACHE_TTL_MS: u64 = 1_000;

const WAITING_CACHE_PRUNE_THRESHOLD: usize = 256;
const WAITING_CACHE_MAX_AGE: Duration = Duration::from_secs(120);
const COMMAND_POLL_INTERVAL: Duration = Duration::from_millis(20);
const CURL_BINARY_PATH: &str = "/usr/bin/curl";
const ALLOWED_LS_RPC_METHODS: [&str; 7] = [
    "CancelCascadeInvocation",
    "GetCascadeTrajectory",
    "GetCascadeTrajectorySteps",
    "CancelCascadeSteps",
    "HandleCascadeUserInteraction",
    "ResolveOutstandingSteps",
    "SmartFocusConversation",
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

/// Active user-interaction prompt waiting on an Antigravity Language Server cascade step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingInteraction {
    pub trajectory_id: String,
    pub step_index: usize,
    pub interaction_kind: String,
    pub tool_name: String,
    pub summary: String,
    pub options: Vec<String>,
    pub questions: Vec<AskQuestionItem>,
    pub args_json: String,
}

impl WaitingInteraction {
    /// Converts this waiting LS interaction into a [`PendingPermissionInfo`] card.
    pub fn to_pending_permission(
        &self,
        session_id: &str,
        parent_session_id: Option<String>,
        subagent_name: Option<String>,
        now_ms: i64,
    ) -> PendingPermissionInfo {
        let trimmed_summary = self.summary.trim();
        let summary = if trimmed_summary.is_empty() {
            self.tool_name.clone()
        } else {
            trimmed_summary.to_string()
        };
        PendingPermissionInfo {
            id: format_ls_permission_id(session_id, self),
            session_id: session_id.to_string(),
            tool_name: self.tool_name.clone(),
            summary,
            args_json: self.args_json.clone(),
            created_at_ms: now_ms,
            questions: self.questions.clone(),
            parent_session_id,
            subagent_name,
        }
    }
}

/// Parsed target encoded inside an LS permission ID (`perm-<sid>-ls-<8-hex>-<step>-<kind>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LsPermissionTarget {
    pub traj_hash: String,
    pub step_index: usize,
    pub interaction_kind: String,
}

/// Errors returned while resolving a waiting Antigravity Language Server interaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LsResolveError {
    NoLanguageServer,
    NoWaitingInteraction,
    DispatchFailed(String),
    RpcError(String),
}

impl fmt::Display for LsResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoLanguageServer => write!(f, "no running Antigravity Language Server found"),
            Self::NoWaitingInteraction => {
                write!(
                    f,
                    "no waiting interaction found in Antigravity Language Server"
                )
            }
            Self::DispatchFailed(msg) => {
                write!(
                    f,
                    "failed to dispatch interaction to Antigravity Language Server: {msg}"
                )
            }
            Self::RpcError(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for LsResolveError {}

/// Standard FIPS 180-4 SHA-256 implementation (zero external crates).
fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(input.len().saturating_add(72));
    padded.extend_from_slice(input);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in padded.chunks_exact(64) {
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let mut a = h[0];
        let mut b = h[1];
        let mut c = h[2];
        let mut d = h[3];
        let mut e = h[4];
        let mut f = h[5];
        let mut g = h[6];
        let mut hh = h[7];

        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Returns the first 4 bytes of SHA-256(`traj_id.trim()`) encoded as 8 lowercase hex chars,
/// matching `agent-manager`'s `trajIDHash`.
pub fn traj_id_hash(traj_id: &str) -> String {
    let digest = sha256_bytes(traj_id.trim().as_bytes());
    format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    )
}

/// Sanitizes an interaction kind for inclusion in a permission ID.
pub fn sanitize_interaction_kind(kind: &str) -> String {
    let filtered: String = kind
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if filtered.is_empty() {
        "unknown".to_string()
    } else {
        filtered
    }
}

/// Formats the deterministic LS permission ID: `perm-<session_id>-ls-<8-hex>-<step>-<kind>`.
pub fn format_ls_permission_id(session_id: &str, waiting: &WaitingInteraction) -> String {
    format!(
        "perm-{session_id}-ls-{}-{}-{}",
        traj_id_hash(&waiting.trajectory_id),
        waiting.step_index,
        sanitize_interaction_kind(&waiting.interaction_kind)
    )
}

/// Parses an LS permission ID into its [`LsPermissionTarget`], or `None` if malformed.
pub fn parse_ls_permission_id(perm_id: &str) -> Option<LsPermissionTarget> {
    let idx = perm_id.rfind("-ls-")?;
    if idx == 0 {
        return None;
    }
    let rest = &perm_id[idx.saturating_add(4)..];
    let mut parts = rest.splitn(3, '-');
    let traj_hash = parts.next()?.trim();
    let step_str = parts.next()?.trim();
    let kind = parts.next()?.trim();
    if traj_hash.len() != 8 || !traj_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    if step_str.is_empty() || !step_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let step_index = step_str.parse::<usize>().ok()?;
    if kind.is_empty() {
        return None;
    }
    Some(LsPermissionTarget {
        traj_hash: traj_hash.to_ascii_lowercase(),
        step_index,
        interaction_kind: kind.to_string(),
    })
}

/// Returns `true` when `perm_id` matches the deterministic LS permission ID format.
pub fn is_ls_permission_id(perm_id: &str) -> bool {
    parse_ls_permission_id(perm_id).is_some()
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

#[derive(Clone)]
struct WaitingCacheEntry {
    interaction: Option<WaitingInteraction>,
    reachable: bool,
    checked_at: Instant,
}

static WAITING_CACHE: LazyLock<Mutex<HashMap<String, WaitingCacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Invalidates the cached LS waiting-interaction lookup for `conversation_id`.
pub fn invalidate_waiting_cache(conversation_id: &str) {
    let id = conversation_id.trim();
    if id.is_empty() {
        return;
    }
    lock_unpoisoned(&WAITING_CACHE).remove(id);
}

/// Clears all cached LS waiting-interaction lookups (used by tests and resets).
pub fn clear_waiting_cache() {
    lock_unpoisoned(&WAITING_CACHE).clear();
}

fn fetch_cascade_trajectory_with_rpc<F>(
    srv: &LsClientConfig,
    conversation_id: &str,
    call_rpc: &mut F,
) -> Result<(String, Vec<Value>), CoreError>
where
    F: FnMut(&LsClientConfig, &str, &Value) -> Result<Value, CoreError>,
{
    let traj_val = call_rpc(
        srv,
        "GetCascadeTrajectory",
        &json!({ "cascadeId": conversation_id }),
    )?;
    let num_total_steps = traj_val
        .get("numTotalSteps")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0);
    let traj_id = traj_val
        .get("trajectory")
        .and_then(|t| t.get("trajectoryId"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut steps = traj_val
        .get("trajectory")
        .and_then(|t| t.get("steps"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut pages = 0usize;
    while steps.len() < num_total_steps && pages < LS_MAX_TRAJECTORY_PAGES {
        pages = pages.saturating_add(1);
        let page_val = call_rpc(
            srv,
            "GetCascadeTrajectorySteps",
            &json!({
                "cascadeId": conversation_id,
                "stepOffset": steps.len(),
            }),
        )?;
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

    Ok((traj_id, steps))
}

fn fetch_cascade_trajectory_tail_with_rpc<F>(
    srv: &LsClientConfig,
    conversation_id: &str,
    tail_window: usize,
    call_rpc: &mut F,
) -> Result<(String, Vec<Value>, usize), CoreError>
where
    F: FnMut(&LsClientConfig, &str, &Value) -> Result<Value, CoreError>,
{
    let window = if tail_window == 0 {
        LS_TAIL_WINDOW
    } else {
        tail_window
    };
    let traj_val = call_rpc(
        srv,
        "GetCascadeTrajectory",
        &json!({ "cascadeId": conversation_id }),
    )?;
    let num_total_steps = traj_val
        .get("numTotalSteps")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0);
    let traj_id = traj_val
        .get("trajectory")
        .and_then(|t| t.get("trajectoryId"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let initial_steps = traj_val
        .get("trajectory")
        .and_then(|t| t.get("steps"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    if num_total_steps <= initial_steps.len() {
        return Ok((traj_id, initial_steps, 0));
    }

    let start_offset = num_total_steps
        .saturating_sub(window)
        .max(initial_steps.len());
    let mut tail_steps = Vec::new();
    let mut offset = start_offset;
    for _page in 0..LS_TAIL_MAX_PAGES {
        if offset >= num_total_steps {
            break;
        }
        let page_val = call_rpc(
            srv,
            "GetCascadeTrajectorySteps",
            &json!({
                "cascadeId": conversation_id,
                "stepOffset": offset,
            }),
        )?;
        let page_steps = page_val
            .get("steps")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if page_steps.is_empty() {
            break;
        }
        offset = offset.saturating_add(page_steps.len());
        tail_steps.extend(page_steps);
    }

    if !tail_steps.is_empty() {
        return Ok((traj_id, tail_steps, start_offset));
    }
    Ok((traj_id, initial_steps, 0))
}

fn extract_file_permission_uri(
    step_map: &serde_json::Map<String, Value>,
    req_int: Option<&serde_json::Map<String, Value>>,
) -> String {
    if let Some(uri) = req_int
        .and_then(|r| r.get("filePermission"))
        .and_then(Value::as_object)
        .and_then(|fp| fp.get("absolutePathUri"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return uri.to_string();
    }
    for (k, v) in step_map {
        if k == "metadata" || k == "requestedInteraction" {
            continue;
        }
        if let Some(uri) = v
            .as_object()
            .and_then(|sub| sub.get("filePermissionRequest"))
            .and_then(Value::as_object)
            .and_then(|fpr| fpr.get("absolutePathUri"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return uri.to_string();
        }
    }
    String::new()
}

fn extract_step_command_line(step_map: &serde_json::Map<String, Value>) -> String {
    let Some(rc) = step_map.get("runCommand").and_then(Value::as_object) else {
        return String::new();
    };
    for key in ["commandLine", "proposedCommandLine"] {
        if let Some(cmd) = rc
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return cmd.to_string();
        }
    }
    if let Some(base) = rc
        .get("command")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let mut parts = vec![base.to_string()];
        if let Some(args) = rc.get("args").and_then(Value::as_array) {
            for arg in args {
                if let Some(s) = arg.as_str().filter(|s| !s.is_empty()) {
                    parts.push(s.to_string());
                }
            }
        }
        return parts.join(" ");
    }
    String::new()
}

fn extract_waiting_interaction_from_steps(
    conversation_id: &str,
    main_traj_id: &str,
    steps: &[Value],
    base_offset: usize,
    allow_pending: bool,
) -> Option<(WaitingInteraction, usize, Value)> {
    let default_traj = if main_traj_id.trim().is_empty() {
        conversation_id
    } else {
        main_traj_id
    };
    for local_idx in (0..steps.len()).rev() {
        let step_val = &steps[local_idx];
        let Some(step_map) = step_val.as_object() else {
            continue;
        };
        let status_str = step_map.get("status").and_then(Value::as_str).unwrap_or("");
        if allow_pending {
            if !status_str.is_empty()
                && status_str != "CORTEX_STEP_STATUS_WAITING"
                && status_str != "CORTEX_STEP_STATUS_PENDING"
            {
                continue;
            }
        } else if status_str != "CORTEX_STEP_STATUS_WAITING" {
            continue;
        }

        let req_int = step_map
            .get("requestedInteraction")
            .and_then(Value::as_object);
        let file_perm_uri = extract_file_permission_uri(step_map, req_int);
        let ask_spec = req_int
            .and_then(|r| r.get("askQuestion"))
            .and_then(Value::as_object)
            .or_else(|| step_map.get("askQuestion").and_then(Value::as_object));
        let is_waiting_run_cmd =
            status_str == "CORTEX_STEP_STATUS_WAITING" && step_map.get("runCommand").is_some();
        let req_len = req_int.map_or(0, serde_json::Map::len);
        if req_len == 0 && file_perm_uri.is_empty() && ask_spec.is_none() && !is_waiting_run_cmd {
            continue;
        }

        let global_idx = base_offset.saturating_add(local_idx);
        let mut traj_id = default_traj.to_string();
        let mut step_idx = global_idx;
        if let Some(src_info) = step_map
            .get("metadata")
            .and_then(Value::as_object)
            .and_then(|m| m.get("sourceTrajectoryStepInfo"))
            .and_then(Value::as_object)
        {
            if let Some(tid) = src_info
                .get("trajectoryId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                traj_id = tid.to_string();
            }
            if let Some(idx) = src_info
                .get("stepIndex")
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
            {
                step_idx = idx;
            } else if src_info.get("trajectoryId").is_some() {
                step_idx = 0;
            }
        }

        let mut w = WaitingInteraction {
            trajectory_id: traj_id,
            step_index: step_idx,
            interaction_kind: String::new(),
            tool_name: String::new(),
            summary: String::new(),
            options: Vec::new(),
            questions: Vec::new(),
            args_json: String::new(),
        };

        if !file_perm_uri.is_empty() {
            w.interaction_kind = "filePermission".to_string();
            w.tool_name = "file_permission".to_string();
            w.summary = file_perm_uri
                .strip_prefix("file://")
                .unwrap_or(&file_perm_uri)
                .to_string();
            w.args_json = json!({
                "Path": w.summary,
                "absolutePathUri": file_perm_uri,
            })
            .to_string();
        } else if let Some(perm_val) = req_int.and_then(|r| r.get("permission")) {
            w.interaction_kind = "permission".to_string();
            let mut cmd_line = extract_step_command_line(step_map);
            if cmd_line.is_empty()
                && let Some(target) = perm_val
                    .as_object()
                    .and_then(|p| p.get("resource"))
                    .and_then(Value::as_object)
                    .and_then(|r| r.get("target"))
                    .and_then(Value::as_str)
            {
                cmd_line = target.to_string();
            }
            w.tool_name = if step_map.get("runCommand").is_some() {
                "run_command".to_string()
            } else {
                "permission".to_string()
            };
            let trimmed = cmd_line.trim();
            w.summary = if trimmed.is_empty() {
                w.tool_name.clone()
            } else {
                trimmed.to_string()
            };
            if perm_val.is_object() {
                w.args_json = perm_val.to_string();
            }
        } else if let Some(ask_map) = ask_spec {
            w.interaction_kind = "askQuestion".to_string();
            w.tool_name = "ask_question".to_string();
            let ask_val = Value::Object(ask_map.clone());
            w.questions = parse_ask_question_items(&ask_val);
            if let Some(first_q) = w.questions.first() {
                w.summary = first_q.question.clone();
                w.options = first_q.options.clone();
            } else if let Some(raw_q) = ask_map
                .get("questions")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                w.summary = raw_q.to_string();
            } else {
                w.summary = "ask_question".to_string();
            }
            w.args_json = ask_val.to_string();
        } else if req_int.is_some_and(|r| r.contains_key("runCommand")) || is_waiting_run_cmd {
            w.interaction_kind = "runCommand".to_string();
            w.tool_name = "run_command".to_string();
            let cmd = extract_step_command_line(step_map);
            let trimmed = cmd.trim();
            w.summary = if trimmed.is_empty() {
                "run_command".to_string()
            } else {
                trimmed.to_string()
            };
            w.args_json = json!({ "CommandLine": w.summary }).to_string();
        } else {
            const KNOWN_KEYS: [&str; 8] = [
                "openBrowserUrl",
                "captureBrowserScreenshot",
                "executeBrowserJavascript",
                "mcp",
                "readUrlContent",
                "browserAction",
                "sendCommandInput",
                "approvalInteraction",
            ];
            let matched_key = req_int
                .and_then(|r| {
                    KNOWN_KEYS
                        .iter()
                        .copied()
                        .find(|k| r.contains_key(*k))
                        .map(str::to_string)
                        .or_else(|| {
                            let mut keys: Vec<&String> = r.keys().collect();
                            keys.sort();
                            keys.first().map(|k| (*k).clone())
                        })
                })
                .unwrap_or_else(|| "permission".to_string());
            w.interaction_kind = matched_key.clone();
            w.tool_name = matched_key.clone();
            w.summary = matched_key;
            if let Some(r) = req_int {
                w.args_json = Value::Object(r.clone()).to_string();
            }
        }
        return Some((w, global_idx, step_val.clone()));
    }
    None
}

/// Inspects candidate Language Server endpoints for an active `CORTEX_STEP_STATUS_WAITING`
/// interaction using an injectable RPC caller.
///
/// The second return value is `true` iff at least one LS responded cleanly to the trajectory query.
pub fn inspect_waiting_interaction_with_rpc<F>(
    conversation_id: &str,
    servers: &[LsClientConfig],
    mut call_rpc: F,
) -> (Option<WaitingInteraction>, bool)
where
    F: FnMut(&LsClientConfig, &str, &Value) -> Result<Value, CoreError>,
{
    let id = conversation_id.trim();
    if id.is_empty() || id.starts_with("agy-") || servers.is_empty() {
        return (None, false);
    }

    let mut found = None;
    let mut reachable = false;
    for srv in servers {
        let Ok((traj_id, steps, base_offset)) =
            fetch_cascade_trajectory_tail_with_rpc(srv, id, LS_TAIL_WINDOW, &mut call_rpc)
        else {
            continue;
        };
        reachable = true;
        if let Some((waiting, _, _)) =
            extract_waiting_interaction_from_steps(id, &traj_id, &steps, base_offset, false)
        {
            found = Some(waiting);
            break;
        }
    }
    (found, reachable)
}

/// Queries running local Antigravity Language Servers (with a 1s per-cascade cache) for any
/// active `CORTEX_STEP_STATUS_WAITING` user interaction prompt.
pub fn inspect_waiting_interaction_direct(
    conversation_id: &str,
) -> (Option<WaitingInteraction>, bool) {
    let id = conversation_id.trim();
    if id.is_empty() || id.starts_with("agy-") {
        return (None, false);
    }
    let ttl = Duration::from_millis(LS_WAITING_CACHE_TTL_MS);
    {
        let cache = lock_unpoisoned(&WAITING_CACHE);
        if let Some(entry) = cache.get(id)
            && entry.checked_at.elapsed() < ttl
        {
            return (entry.interaction.clone(), entry.reachable);
        }
    }

    let servers = discover_language_servers();
    if servers.is_empty() {
        return (None, false);
    }
    let (found, reachable) = inspect_waiting_interaction_with_rpc(id, &servers, call_ls_rpc_curl);

    let now = Instant::now();
    let mut cache = lock_unpoisoned(&WAITING_CACHE);
    cache.insert(
        id.to_string(),
        WaitingCacheEntry {
            interaction: found.clone(),
            reachable,
            checked_at: now,
        },
    );
    if cache.len() > WAITING_CACHE_PRUNE_THRESHOLD {
        cache.retain(|_, entry| {
            now.saturating_duration_since(entry.checked_at) <= WAITING_CACHE_MAX_AGE
        });
    }
    (found, reachable)
}

fn strip_recommended_prefix(raw: &str) -> String {
    let (_, clean) = crate::questions::split_recommended_option(raw);
    clean
}

fn match_ask_option_id(opts: &[Value], sel: &str) -> String {
    let sel_trim = sel.trim();
    if sel_trim.is_empty() {
        return String::new();
    }
    let sel_clean = strip_recommended_prefix(sel_trim);

    // Pass 1: exact match (raw or with recommendation prefix stripped).
    for opt in opts {
        let Some(opt_map) = opt.as_object() else {
            continue;
        };
        let opt_text = opt_map
            .get("text")
            .and_then(|v| match v {
                Value::Null => None,
                Value::String(s) => Some(s.trim().to_string()),
                other => Some(other.to_string()),
            })
            .unwrap_or_default();
        let opt_id = opt_map
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let opt_clean = strip_recommended_prefix(&opt_text);
        if opt_text == sel_trim || (!sel_clean.is_empty() && opt_clean == sel_clean) {
            return if !opt_id.is_empty() {
                opt_id.to_string()
            } else {
                opt_text
            };
        }
    }

    // Pass 2: substring fallback.
    for opt in opts {
        let Some(opt_map) = opt.as_object() else {
            continue;
        };
        let opt_text = opt_map.get("text").and_then(Value::as_str).unwrap_or("");
        let opt_id = opt_map.get("id").and_then(Value::as_str).unwrap_or("");
        if !opt_text.is_empty()
            && (opt_text.contains(sel_trim)
                || sel_trim.contains(opt_text)
                || (!sel_clean.is_empty() && opt_text.contains(&sel_clean)))
        {
            return if !opt_id.is_empty() {
                opt_id.to_string()
            } else {
                opt_text.to_string()
            };
        }
    }
    String::new()
}

fn matches_target(w: &WaitingInteraction, target: Option<&LsPermissionTarget>) -> bool {
    let Some(t) = target else {
        return true;
    };
    traj_id_hash(&w.trajectory_id) == t.traj_hash
        && w.step_index == t.step_index
        && sanitize_interaction_kind(&w.interaction_kind) == t.interaction_kind
}

fn build_interaction_payload(
    step_map: &serde_json::Map<String, Value>,
    allow: bool,
    selected_option: Option<&str>,
    answers: Option<&[AskQuestionAnswer]>,
    traj_id: &str,
    step_idx: usize,
) -> Value {
    let req_int = step_map
        .get("requestedInteraction")
        .and_then(Value::as_object);
    let file_perm_uri = extract_file_permission_uri(step_map, req_int);
    let ask_spec = req_int
        .and_then(|r| r.get("askQuestion"))
        .and_then(Value::as_object)
        .or_else(|| step_map.get("askQuestion").and_then(Value::as_object));
    let status_str = step_map.get("status").and_then(Value::as_str).unwrap_or("");
    let is_waiting_run_cmd =
        status_str == "CORTEX_STEP_STATUS_WAITING" && step_map.get("runCommand").is_some();
    let sel_opt = selected_option.map(str::trim).unwrap_or("");

    let mut interaction = serde_json::Map::new();
    interaction.insert("trajectoryId".to_string(), json!(traj_id));
    interaction.insert("stepIndex".to_string(), json!(step_idx));

    if !file_perm_uri.is_empty() {
        interaction.insert(
            "filePermission".to_string(),
            json!({
                "allow": allow,
                "scope": "PERMISSION_SCOPE_ONCE",
                "absolutePathUri": file_perm_uri,
            }),
        );
    } else if req_int.is_some_and(|r| r.contains_key("permission")) {
        let mut perm_payload = json!({
            "allow": allow,
            "scope": "PERMISSION_SCOPE_ONCE",
        });
        if !allow
            && !sel_opt.is_empty()
            && let Some(obj) = perm_payload.as_object_mut()
        {
            obj.insert("userDenyInstruction".to_string(), json!(sel_opt));
        }
        interaction.insert("permission".to_string(), perm_payload);
    } else if let Some(ask_map) = ask_spec {
        let mut responses = Vec::new();
        if let Some(questions) = ask_map.get("questions").and_then(Value::as_array) {
            for (q_idx, q_raw) in questions.iter().enumerate() {
                let Some(q_map) = q_raw.as_object() else {
                    continue;
                };
                let q_text = q_map.get("question").and_then(Value::as_str).unwrap_or("");
                let mut entry = serde_json::Map::new();
                entry.insert(
                    "question".to_string(),
                    q_map.get("question").cloned().unwrap_or(Value::Null),
                );
                if !allow {
                    entry.insert("skipped".to_string(), json!(true));
                    responses.push(Value::Object(entry));
                    continue;
                }
                if let Some(ans_slice) = answers.filter(|a| !a.is_empty()) {
                    let matched = ans_slice
                        .iter()
                        .find(|a| {
                            !a.question.trim().is_empty() && a.question.trim() == q_text.trim()
                        })
                        .or_else(|| {
                            ans_slice
                                .get(q_idx)
                                .filter(|a| a.question.trim().is_empty())
                        });
                    let Some(matched_ans) = matched else {
                        entry.insert("skipped".to_string(), json!(true));
                        responses.push(Value::Object(entry));
                        continue;
                    };
                    if matched_ans.skipped {
                        entry.insert("skipped".to_string(), json!(true));
                        responses.push(Value::Object(entry));
                        continue;
                    }
                    let mut matched_ids = Vec::new();
                    let mut seen_ids = HashSet::new();
                    if let Some(opts) = q_map.get("options").and_then(Value::as_array) {
                        for sel in &matched_ans.selected_options {
                            let id = match_ask_option_id(opts, sel);
                            if !id.is_empty() && seen_ids.insert(id.clone()) {
                                matched_ids.push(id);
                            }
                        }
                    }
                    if !matched_ids.is_empty() {
                        entry.insert("selectedOptionIds".to_string(), json!(matched_ids));
                    }
                    let custom = matched_ans.custom_text.trim();
                    if !custom.is_empty() {
                        entry.insert("writeInResponse".to_string(), json!(custom));
                    } else if matched_ids.is_empty() && !matched_ans.selected_options.is_empty() {
                        entry.insert(
                            "writeInResponse".to_string(),
                            json!(matched_ans.selected_options.join(", ")),
                        );
                    }
                    responses.push(Value::Object(entry));
                    continue;
                }
                let matched_id = q_map
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|opts| match_ask_option_id(opts, sel_opt))
                    .unwrap_or_default();
                if !matched_id.is_empty() {
                    entry.insert("selectedOptionIds".to_string(), json!([matched_id]));
                } else if !sel_opt.is_empty() {
                    entry.insert("writeInResponse".to_string(), json!(sel_opt));
                }
                responses.push(Value::Object(entry));
            }
        }
        if !allow && responses.is_empty() {
            interaction.insert("askQuestion".to_string(), json!({ "cancelled": true }));
        } else {
            interaction.insert(
                "askQuestion".to_string(),
                json!({ "responses": responses, "cancelled": false }),
            );
        }
    } else if req_int.is_some_and(|r| r.contains_key("runCommand")) || is_waiting_run_cmd {
        let cmd_line = extract_step_command_line(step_map);
        interaction.insert(
            "runCommand".to_string(),
            json!({
                "confirm": allow,
                "proposedCommandLine": cmd_line,
                "submittedCommandLine": cmd_line,
            }),
        );
    } else {
        const CONFIRM_KEYS: [&str; 8] = [
            "openBrowserUrl",
            "captureBrowserScreenshot",
            "executeBrowserJavascript",
            "mcp",
            "readUrlContent",
            "browserAction",
            "sendCommandInput",
            "approvalInteraction",
        ];
        if let Some(key) =
            req_int.and_then(|r| CONFIRM_KEYS.iter().copied().find(|k| r.contains_key(*k)))
        {
            interaction.insert(key.to_string(), json!({ "confirm": allow }));
        } else {
            interaction.insert(
                "permission".to_string(),
                json!({
                    "allow": allow,
                    "scope": "PERMISSION_SCOPE_ONCE",
                }),
            );
        }
    }

    Value::Object(interaction)
}

/// Resolves a waiting LS interaction using an injectable RPC caller, verifying `target`
/// (when supplied) before issuing `HandleCascadeUserInteraction`.
pub fn resolve_targeted_interaction_with_rpc<F>(
    conversation_id: &str,
    target: Option<&LsPermissionTarget>,
    allow: bool,
    selected_option: Option<&str>,
    answers: Option<&[AskQuestionAnswer]>,
    servers: &[LsClientConfig],
    mut call_rpc: F,
) -> Result<(), LsResolveError>
where
    F: FnMut(&LsClientConfig, &str, &Value) -> Result<Value, CoreError>,
{
    let id = conversation_id.trim();
    if id.is_empty() || id.starts_with("agy-") {
        return Err(LsResolveError::NoWaitingInteraction);
    }
    if servers.is_empty() {
        return Err(LsResolveError::NoLanguageServer);
    }

    let mut last_err: Option<String> = None;
    let mut any_trajectory_ok = false;
    let mut any_found_waiting = false;

    for srv in servers {
        let (mut main_traj_id, mut steps, base_offset) =
            match fetch_cascade_trajectory_tail_with_rpc(srv, id, LS_TAIL_WINDOW, &mut call_rpc) {
                Ok(triple) => triple,
                Err(err) => {
                    last_err = Some(err.to_string());
                    continue;
                }
            };
        any_trajectory_ok = true;
        if main_traj_id.trim().is_empty() {
            main_traj_id = id.to_string();
        }

        let mut found =
            extract_waiting_interaction_from_steps(id, &main_traj_id, &steps, base_offset, true);
        if found.is_none()
            && base_offset > 0
            && let Ok((full_traj_id, full_steps)) =
                fetch_cascade_trajectory_with_rpc(srv, id, &mut call_rpc)
        {
            if !full_traj_id.trim().is_empty() {
                main_traj_id = full_traj_id;
            }
            steps = full_steps;
            found = extract_waiting_interaction_from_steps(id, &main_traj_id, &steps, 0, true);
        }

        let Some((waiting, global_idx, step_val)) = found else {
            continue;
        };
        if !matches_target(&waiting, target) {
            continue;
        }
        let Some(step_map) = step_val.as_object() else {
            continue;
        };
        any_found_waiting = true;

        let mut candidates = vec![(waiting.trajectory_id.clone(), waiting.step_index)];
        if main_traj_id != waiting.trajectory_id {
            candidates.push((main_traj_id.clone(), waiting.step_index));
        }
        if (global_idx != waiting.step_index || main_traj_id != waiting.trajectory_id)
            && !candidates
                .iter()
                .any(|(tid, sidx)| tid == &main_traj_id && *sidx == global_idx)
        {
            candidates.push((main_traj_id.clone(), global_idx));
        }

        let mut handle_err: Option<String> = None;
        for (cand_tid, cand_idx) in candidates {
            let interaction = build_interaction_payload(
                step_map,
                allow,
                selected_option,
                answers,
                &cand_tid,
                cand_idx,
            );
            match call_rpc(
                srv,
                "HandleCascadeUserInteraction",
                &json!({
                    "cascadeId": id,
                    "interaction": interaction,
                }),
            ) {
                Ok(_) => {
                    let _ = call_rpc(srv, "SmartFocusConversation", &json!({ "cascadeId": id }));
                    return Ok(());
                }
                Err(err) => handle_err = Some(err.to_string()),
            }
        }

        // Fallback on confirmed matching waiting step.
        let fallback_res = if allow {
            call_rpc(srv, "ResolveOutstandingSteps", &json!({ "cascadeId": id }))
        } else {
            call_rpc(
                srv,
                "CancelCascadeSteps",
                &json!({
                    "cascadeId": id,
                    "stepIndices": [global_idx],
                }),
            )
        };
        match fallback_res {
            Ok(_) => {
                let _ = call_rpc(srv, "SmartFocusConversation", &json!({ "cascadeId": id }));
                return Ok(());
            }
            Err(err) => {
                last_err = Some(match handle_err {
                    Some(prev) => format!("{prev}; fallback failed: {err}"),
                    None => err.to_string(),
                });
            }
        }
    }

    if any_found_waiting {
        return Err(LsResolveError::DispatchFailed(
            last_err.unwrap_or_else(|| "all RPC attempts failed".to_string()),
        ));
    }
    if any_trajectory_ok {
        return Err(LsResolveError::NoWaitingInteraction);
    }
    Err(LsResolveError::RpcError(last_err.unwrap_or_else(|| {
        "failed to resolve interaction via Language Server".to_string()
    })))
}

/// Discovers running local Antigravity Language Servers and resolves a targeted waiting interaction.
pub fn resolve_targeted_interaction_direct(
    conversation_id: &str,
    target: Option<&LsPermissionTarget>,
    allow: bool,
    selected_option: Option<&str>,
    answers: Option<&[AskQuestionAnswer]>,
) -> Result<(), LsResolveError> {
    invalidate_waiting_cache(conversation_id);
    let servers = discover_language_servers();
    let res = resolve_targeted_interaction_with_rpc(
        conversation_id,
        target,
        allow,
        selected_option,
        answers,
        &servers,
        call_ls_rpc_curl,
    );
    invalidate_waiting_cache(conversation_id);
    res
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

    #[test]
    fn sha256_vectors_and_ls_permission_id_roundtrip() {
        let hex_of =
            |b: &[u8]| -> String { sha256_bytes(b).iter().map(|v| format!("{v:02x}")).collect() };
        assert_eq!(
            hex_of(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex_of(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex_of(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );

        let w = WaitingInteraction {
            trajectory_id: "traj-123".to_string(),
            step_index: 7,
            interaction_kind: "run/Command!".to_string(),
            tool_name: "run_command".to_string(),
            summary: "echo hi".to_string(),
            options: Vec::new(),
            questions: Vec::new(),
            args_json: "{}".to_string(),
        };
        let pid = format_ls_permission_id("conv-1", &w);
        assert!(is_ls_permission_id(&pid));
        let parsed = parse_ls_permission_id(&pid).expect("parse valid ls perm id");
        assert_eq!(parsed.traj_hash, traj_id_hash("traj-123"));
        assert_eq!(parsed.step_index, 7);
        assert_eq!(parsed.interaction_kind, "runCommand");

        assert!(!is_ls_permission_id("hook-perm-1"));
        assert!(!is_ls_permission_id("-ls-a1b2c3d4-1-runCommand"));
        assert!(!is_ls_permission_id("perm-s-ls-short-1-runCommand"));
        assert!(!is_ls_permission_id("perm-s-ls-a1b2c3d4-bad-runCommand"));
    }

    #[test]
    fn inspect_waiting_interaction_handles_tail_pagination_kinds_and_errors() {
        let srv = LsClientConfig {
            address: "127.0.0.1:41000".to_string(),
            csrf_token: "tok".to_string(),
            use_https: false,
        };
        let mut saw_offsets = Vec::new();
        let (waiting, reachable) = inspect_waiting_interaction_with_rpc(
            "conv-tail",
            std::slice::from_ref(&srv),
            |_, method, body| match method {
                "GetCascadeTrajectory" => Ok(json!({
                    "numTotalSteps": 40,
                    "trajectory": { "trajectoryId": "main-t", "steps": [{ "status": "CORTEX_STEP_STATUS_DONE" }] }
                })),
                "GetCascadeTrajectorySteps" => {
                    if let Some(off) = body.get("stepOffset").and_then(Value::as_u64) {
                        saw_offsets.push(off);
                    }
                    Ok(json!({
                        "steps": [
                            {
                                "status": "CORTEX_STEP_STATUS_WAITING",
                                "metadata": { "sourceTrajectoryStepInfo": { "trajectoryId": "sub-t", "stepIndex": 3 } },
                                "runCommand": { "commandLine": "cargo test" },
                                "requestedInteraction": { "runCommand": {} }
                            }
                        ]
                    }))
                }
                other => Err(CoreError::Ls(format!("unexpected {other}"))),
            },
        );
        assert!(reachable);
        assert_eq!(saw_offsets.first().copied(), Some(15));
        let w = waiting.expect("waiting interaction found");
        assert_eq!(w.trajectory_id, "sub-t");
        assert_eq!(w.step_index, 3);
        assert_eq!(w.interaction_kind, "runCommand");
        assert_eq!(w.summary, "cargo test");

        // File permission + askQuestion + mcp fallback
        let (fp, _) = inspect_waiting_interaction_with_rpc(
            "conv-fp",
            std::slice::from_ref(&srv),
            |_, _, _| {
                Ok(json!({
                    "numTotalSteps": 1,
                    "trajectory": { "trajectoryId": "t-fp", "steps": [{
                        "status": "CORTEX_STEP_STATUS_WAITING",
                        "writeFile": { "filePermissionRequest": { "absolutePathUri": "file:///tmp/secret.txt" } }
                    }]}
                }))
            },
        );
        assert_eq!(fp.unwrap().interaction_kind, "filePermission");

        let (mcp, _) = inspect_waiting_interaction_with_rpc(
            "conv-mcp",
            std::slice::from_ref(&srv),
            |_, _, _| {
                Ok(json!({
                    "numTotalSteps": 1,
                    "trajectory": { "trajectoryId": "t-mcp", "steps": [{
                        "status": "CORTEX_STEP_STATUS_WAITING",
                        "requestedInteraction": { "mcp": { "server": "gh" } }
                    }]}
                }))
            },
        );
        assert_eq!(mcp.unwrap().interaction_kind, "mcp");

        // Page RPC failure MUST return reachable = false (never treat as empty/no waiting!).
        let (w_err, reach_err) =
            inspect_waiting_interaction_with_rpc("conv-err", &[srv], |_, method, _| match method {
                "GetCascadeTrajectory" => Ok(json!({
                    "numTotalSteps": 30,
                    "trajectory": { "trajectoryId": "t-err", "steps": [] }
                })),
                _ => Err(CoreError::Ls("page boom".to_string())),
            });
        assert!(w_err.is_none());
        assert!(!reach_err);
    }

    #[test]
    fn resolve_targeted_interaction_covers_ask_stale_guard_fallbacks_and_rpc_error() {
        let srv = LsClientConfig {
            address: "127.0.0.1:41001".to_string(),
            csrf_token: "tok".to_string(),
            use_https: false,
        };

        // 1. Multi-question askQuestion with exact, stripped Recommended, substring, custom, and skipped.
        let mut recorded_payload = None;
        let answers = vec![
            AskQuestionAnswer {
                question: "Pick framework?".to_string(),
                selected_options: vec!["(Recommended) Rust".to_string()],
                custom_text: String::new(),
                skipped: false,
            },
            AskQuestionAnswer {
                question: "Notes?".to_string(),
                selected_options: Vec::new(),
                custom_text: "ship fast".to_string(),
                skipped: false,
            },
            AskQuestionAnswer {
                question: "Optional?".to_string(),
                selected_options: Vec::new(),
                custom_text: String::new(),
                skipped: true,
            },
        ];
        resolve_targeted_interaction_with_rpc(
            "conv-ask",
            None,
            true,
            None,
            Some(&answers),
            std::slice::from_ref(&srv),
            |_, method, body| match method {
                "GetCascadeTrajectory" => Ok(json!({
                    "numTotalSteps": 1,
                    "trajectory": { "trajectoryId": "t-ask", "steps": [{
                        "status": "CORTEX_STEP_STATUS_WAITING",
                        "requestedInteraction": {
                            "askQuestion": {
                                "questions": [
                                    { "question": "Pick framework?", "options": [{ "id": "opt-rust", "text": "Rust" }, { "id": "opt-go", "text": "Go" }] },
                                    { "question": "Notes?", "options": [] },
                                    { "question": "Optional?", "options": [{ "id": "opt-y", "text": "Yes" }] }
                                ]
                            }
                        }
                    }]}
                })),
                "HandleCascadeUserInteraction" => {
                    recorded_payload = Some(body.clone());
                    Ok(json!({}))
                }
                "SmartFocusConversation" => Ok(json!({})),
                other => Err(CoreError::Ls(format!("unexpected {other}"))),
            },
        )
        .expect("ask resolution succeeds");
        let resp = recorded_payload.unwrap()["interaction"]["askQuestion"]["responses"]
            .as_array()
            .cloned()
            .unwrap();
        assert_eq!(resp[0]["selectedOptionIds"], json!(["opt-rust"]));
        assert_eq!(resp[1]["writeInResponse"], json!("ship fast"));
        assert_eq!(resp[2]["skipped"], json!(true));

        // 2. Stale target mismatch -> Err(NoWaitingInteraction) with ZERO HandleCascadeUserInteraction calls.
        let mut handle_calls = 0usize;
        let stale_target = LsPermissionTarget {
            traj_hash: traj_id_hash("old-traj"),
            step_index: 0,
            interaction_kind: "permission".to_string(),
        };
        let stale_err = resolve_targeted_interaction_with_rpc(
            "conv-stale",
            Some(&stale_target),
            true,
            None,
            None,
            std::slice::from_ref(&srv),
            |_, method, _| match method {
                "GetCascadeTrajectory" => Ok(json!({
                    "numTotalSteps": 1,
                    "trajectory": { "trajectoryId": "new-traj", "steps": [{
                        "status": "CORTEX_STEP_STATUS_WAITING",
                        "runCommand": { "commandLine": "rm -rf build" },
                        "requestedInteraction": { "runCommand": {} }
                    }]}
                })),
                "HandleCascadeUserInteraction" => {
                    handle_calls += 1;
                    Ok(json!({}))
                }
                _ => Ok(json!({})),
            },
        )
        .unwrap_err();
        assert_eq!(stale_err, LsResolveError::NoWaitingInteraction);
        assert_eq!(handle_calls, 0);

        // 3. HandleCascadeUserInteraction failure falls back to ResolveOutstandingSteps (allow) / CancelCascadeSteps (deny).
        let mut fallback_method = None;
        resolve_targeted_interaction_with_rpc(
            "conv-fb-allow",
            None,
            true,
            None,
            None,
            std::slice::from_ref(&srv),
            |_, method, _| match method {
                "GetCascadeTrajectory" => Ok(json!({
                    "numTotalSteps": 1,
                    "trajectory": { "trajectoryId": "t-fb", "steps": [{
                        "status": "CORTEX_STEP_STATUS_WAITING",
                        "requestedInteraction": { "permission": {} }
                    }]}
                })),
                "HandleCascadeUserInteraction" => Err(CoreError::Ls("unsupported".into())),
                "ResolveOutstandingSteps" => {
                    fallback_method = Some(method.to_string());
                    Ok(json!({}))
                }
                _ => Ok(json!({})),
            },
        )
        .expect("allow fallback succeeds");
        assert_eq!(fallback_method.as_deref(), Some("ResolveOutstandingSteps"));

        let mut deny_method = None;
        resolve_targeted_interaction_with_rpc(
            "conv-fb-deny",
            None,
            false,
            Some("no thanks"),
            None,
            std::slice::from_ref(&srv),
            |_, method, _| match method {
                "GetCascadeTrajectory" => Ok(json!({
                    "numTotalSteps": 1,
                    "trajectory": { "trajectoryId": "t-fb2", "steps": [{
                        "status": "CORTEX_STEP_STATUS_WAITING",
                        "requestedInteraction": { "permission": {} }
                    }]}
                })),
                "HandleCascadeUserInteraction" => Err(CoreError::Ls("unsupported".into())),
                "CancelCascadeSteps" => {
                    deny_method = Some(method.to_string());
                    Ok(json!({}))
                }
                _ => Ok(json!({})),
            },
        )
        .expect("deny fallback succeeds");
        assert_eq!(deny_method.as_deref(), Some("CancelCascadeSteps"));

        // 4. Trajectory RPC failure returns RpcError (never NoWaitingInteraction).
        let rpc_err = resolve_targeted_interaction_with_rpc(
            "conv-rpc-err",
            None,
            true,
            None,
            None,
            &[srv],
            |_, _, _| Err(CoreError::Ls("connection refused".into())),
        )
        .unwrap_err();
        assert!(
            matches!(rpc_err, LsResolveError::RpcError(msg) if msg.contains("connection refused"))
        );
    }

    #[test]
    fn real_loopback_http_resolve_interaction_roundtrips_via_curl() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().unwrap();

        let server_thread = thread::spawn(move || {
            let mut seen_paths = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(5);
            while seen_paths.len() < 3 && Instant::now() < deadline {
                let mut stream = match listener.accept() {
                    Ok((s, _)) => s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(_) => break,
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_string();
                let resp_body = if path.ends_with("/GetCascadeTrajectory") {
                    json!({
                        "numTotalSteps": 1,
                        "trajectory": { "trajectoryId": "loop-t", "steps": [{
                            "status": "CORTEX_STEP_STATUS_WAITING",
                            "runCommand": { "commandLine": "echo ok" },
                            "requestedInteraction": { "runCommand": {} }
                        }]}
                    })
                    .to_string()
                } else {
                    "{}".to_string()
                };
                seen_paths.push(path);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
            seen_paths
        });

        let cfg = LsClientConfig {
            address: addr.to_string(),
            csrf_token: "loop-csrf".to_string(),
            use_https: false,
        };
        let res = resolve_targeted_interaction_with_rpc(
            "conv-loop",
            None,
            true,
            None,
            None,
            &[cfg],
            call_ls_rpc_curl,
        );
        let paths = server_thread.join().unwrap();
        res.expect("loopback curl resolution succeeded");
        assert!(paths.iter().any(|p| p.ends_with("/GetCascadeTrajectory")));
        assert!(
            paths
                .iter()
                .any(|p| p.ends_with("/HandleCascadeUserInteraction"))
        );
        assert!(paths.iter().any(|p| p.ends_with("/SmartFocusConversation")));
    }
}
