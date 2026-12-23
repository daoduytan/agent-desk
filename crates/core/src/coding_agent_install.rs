//! Allowlisted local CLI installation catalog, host tool detection, and
//! non-interactive installer execution for the integrated coding agents.
//!
//! Ported from `../agent-manager/internal/codingagents/{catalog,detect,installer,manager}.go`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::models::AgentType;

/// Default maximum duration for a single CLI installation job (5 minutes).
pub const DEFAULT_INSTALL_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Default maximum bytes retained in [`TailLogBuffer`] (32 KiB).
pub const DEFAULT_MAX_LOG_BYTES: usize = 32 * 1024;

/// Prefix prepended when [`TailLogBuffer`] drops older log output.
pub const LOG_TRUNCATED_PREFIX: &str = "...(truncated)\n";

/// Whether an install method can be executed directly by the app or is manual guidance only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallKind {
    Command,
    Manual,
}

/// Lifecycle phase of an agent CLI installation job.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallPhase {
    #[default]
    Idle,
    Installing,
    Success,
    Error,
}

/// User-facing install method metadata for a coding agent on the current host OS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallMethod {
    pub id: String,
    pub label: String,
    pub kind: InstallKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub os: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_bin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
    pub recommended: bool,
}

/// Allowlisted, non-interactive command execution specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallExecSpec {
    Direct {
        bin: &'static str,
        args: &'static [&'static str],
    },
    UnixShellScript(&'static str),
    WindowsPowerShellScript(&'static str),
}

impl InstallExecSpec {
    /// Returns `true` when this spec can be executed on `host_os`.
    pub fn valid_for_os(&self, host_os: &str) -> bool {
        let target = normalize_os(host_os);
        match self {
            Self::Direct { bin, .. } => !bin.trim().is_empty(),
            Self::UnixShellScript(script) => target != "windows" && !script.trim().is_empty(),
            Self::WindowsPowerShellScript(script) => {
                target == "windows" && !script.trim().is_empty()
            }
        }
    }
}

/// Internal pair of public install method metadata and its allowlisted exec spec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallMethodSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub kind: InstallKind,
    pub os: &'static [&'static str],
    pub requires_bin: Option<&'static str>,
    pub command: Option<&'static str>,
    pub notes: Option<&'static str>,
    pub recommended: bool,
    pub exec: Option<InstallExecSpec>,
}

/// Current installation state for a single coding agent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallState {
    pub phase: InstallPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub log: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
}

impl InstallState {
    pub fn is_installing(&self) -> bool {
        self.phase == InstallPhase::Installing
    }
}

/// Errors produced when validating or running a coding agent CLI install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentInstallError {
    UnknownAgent(String),
    InvalidMethod { agent: String, method_id: String },
    MethodUnavailable { method_id: String, reason: String },
    AlreadyRunning(String),
    TimedOut(Duration),
    ExitFailure { code: Option<i32>, message: String },
    Io(String),
}

impl fmt::Display for AgentInstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownAgent(agent) => write!(f, "Unknown coding agent '{agent}'"),
            Self::InvalidMethod { agent, method_id } => {
                write!(f, "Invalid install method '{method_id}' for '{agent}'")
            }
            Self::MethodUnavailable { method_id, reason } => {
                write!(f, "Install method '{method_id}' is unavailable: {reason}")
            }
            Self::AlreadyRunning(agent) => {
                write!(f, "An installation for '{agent}' is already running")
            }
            Self::TimedOut(duration) => {
                write!(f, "Installation timed out after {}s", duration.as_secs())
            }
            Self::ExitFailure {
                code: Some(c),
                message,
            } => {
                write!(f, "Installer exited with status {c}: {message}")
            }
            Self::ExitFailure {
                code: None,
                message,
            } => {
                write!(f, "Installer terminated unexpectedly: {message}")
            }
            Self::Io(err) => write!(f, "Failed to run installer: {err}"),
        }
    }
}

impl std::error::Error for AgentInstallError {}

/// Bounded, UTF-8-safe tail buffer for streaming installer output logs.
#[derive(Debug, Clone)]
pub struct TailLogBuffer {
    max_bytes: usize,
    data: Vec<u8>,
    truncated: bool,
}

impl TailLogBuffer {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes: if max_bytes == 0 {
                DEFAULT_MAX_LOG_BYTES
            } else {
                max_bytes
            },
            data: Vec::new(),
            truncated: false,
        }
    }

    pub fn append_line(&mut self, line: &str) {
        if !self.data.is_empty() {
            self.data.push(b'\n');
        }
        self.data.extend_from_slice(line.as_bytes());

        let limit = if self.truncated && self.max_bytes > LOG_TRUNCATED_PREFIX.len() {
            self.max_bytes - LOG_TRUNCATED_PREFIX.len()
        } else {
            self.max_bytes
        };

        if self.data.len() > limit {
            self.truncated = true;
            let keep = if self.max_bytes > LOG_TRUNCATED_PREFIX.len() {
                self.max_bytes - LOG_TRUNCATED_PREFIX.len()
            } else {
                self.max_bytes
            };
            let mut start = self.data.len().saturating_sub(keep);
            // Advance past UTF-8 continuation bytes so we never split a multi-byte char.
            while start < self.data.len() && (self.data[start] & 0xC0) == 0x80 {
                start = start.saturating_add(1);
            }
            self.data = self.data[start..].to_vec();
        }
    }

    pub fn as_string(&self) -> String {
        if self.data.is_empty() {
            return String::new();
        }
        let body = String::from_utf8_lossy(&self.data);
        if self.truncated && self.max_bytes > LOG_TRUNCATED_PREFIX.len() {
            format!("{LOG_TRUNCATED_PREFIX}{body}")
        } else {
            body.into_owned()
        }
    }

    pub fn is_truncated(&self) -> bool {
        self.truncated
    }
}

/// Normalizes an OS string (falling back to `std::env::consts::OS` when empty).
pub fn normalize_os(host_os: &str) -> String {
    let trimmed = host_os.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        std::env::consts::OS.to_ascii_lowercase()
    } else if trimmed == "darwin" {
        "macos".to_string()
    } else {
        trimmed
    }
}

fn os_matches(allowed: &[&str], host_os: &str) -> bool {
    if allowed.is_empty() {
        return true;
    }
    let normalized_host = normalize_os(host_os);
    allowed
        .iter()
        .any(|candidate| normalize_os(candidate) == normalized_host)
}

fn unavailable_reason_for_tool(tool: &str) -> String {
    match tool {
        "npm" => "Install npm (Node.js) first".to_string(),
        "powershell" => "Requires PowerShell on Windows".to_string(),
        other => format!("Install {other} first"),
    }
}

/// Returns the built-in allowlisted install method specifications for `agent`.
pub fn builtin_install_specs(agent: &AgentType) -> &'static [InstallMethodSpec] {
    match agent {
        AgentType::Antigravity => ANTIGRAVITY_INSTALLS,
        AgentType::OpenCode => OPENCODE_INSTALLS,
        AgentType::Codex => CODEX_INSTALLS,
        AgentType::Cline => CLINE_INSTALLS,
        AgentType::Cursor => CURSOR_INSTALLS,
        AgentType::Devin => DEVIN_INSTALLS,
        AgentType::Other(_) => &[],
    }
}

/// Returns post-install activation guidance for `agent`, if any.
pub fn post_install_notes(agent: &AgentType) -> Option<&'static str> {
    match agent {
        AgentType::Antigravity => Some(
            "Open Antigravity Desktop and sign in with your Google account to activate the agy CLI and view quota.",
        ),
        AgentType::OpenCode => Some(
            "Run 'opencode auth login' or configure an API key in 'opencode' before starting a session.",
        ),
        AgentType::Codex => {
            Some("Run 'codex' to sign in with your ChatGPT account or configure OPENAI_API_KEY.")
        }
        AgentType::Cline => Some(
            "Run 'cline auth' to sign in to Cline or configure your own provider before starting a session.",
        ),
        AgentType::Cursor => Some(
            "Run 'grok login' to sign in (or 'grok login --device-code' on headless hosts, or set XAI_API_KEY).",
        ),
        AgentType::Devin => Some(
            "Run 'devin auth login' in your terminal to sign in to your Devin account before starting a session.",
        ),
        AgentType::Other(_) => None,
    }
}

const ANTIGRAVITY_INSTALLS: &[InstallMethodSpec] = &[InstallMethodSpec {
    id: "manual-desktop",
    label: "Desktop App & CLI (agy)",
    kind: InstallKind::Manual,
    os: &["darwin", "linux", "windows"],
    requires_bin: None,
    command: Some("agy --version"),
    notes: Some(
        "Install Antigravity Desktop from https://antigravity.google and enable the agy command-line tool in the app.",
    ),
    recommended: true,
    exec: None,
}];

const OPENCODE_INSTALLS: &[InstallMethodSpec] = &[
    InstallMethodSpec {
        id: "brew",
        label: "Homebrew",
        kind: InstallKind::Command,
        os: &["darwin"],
        requires_bin: Some("brew"),
        command: Some("brew install anomalyco/tap/opencode"),
        notes: None,
        recommended: true,
        exec: Some(InstallExecSpec::Direct {
            bin: "brew",
            args: &["install", "anomalyco/tap/opencode"],
        }),
    },
    InstallMethodSpec {
        id: "curl",
        label: "Official script (curl)",
        kind: InstallKind::Command,
        os: &["darwin", "linux"],
        requires_bin: Some("curl"),
        command: Some("curl -fsSL https://opencode.ai/install | bash"),
        notes: None,
        recommended: true,
        exec: Some(InstallExecSpec::UnixShellScript(
            "curl -fsSL https://opencode.ai/install | bash",
        )),
    },
    InstallMethodSpec {
        id: "powershell",
        label: "Official PowerShell",
        kind: InstallKind::Command,
        os: &["windows"],
        requires_bin: Some("powershell"),
        command: Some("irm https://opencode.ai/install | iex"),
        notes: None,
        recommended: true,
        exec: Some(InstallExecSpec::WindowsPowerShellScript(
            "irm https://opencode.ai/install | iex",
        )),
    },
    InstallMethodSpec {
        id: "npm",
        label: "npm (Node.js)",
        kind: InstallKind::Command,
        os: &["darwin", "linux", "windows"],
        requires_bin: Some("npm"),
        command: Some("npm install -g opencode-ai"),
        notes: None,
        recommended: false,
        exec: Some(InstallExecSpec::Direct {
            bin: "npm",
            args: &["install", "-g", "opencode-ai"],
        }),
    },
];

const CODEX_INSTALLS: &[InstallMethodSpec] = &[
    InstallMethodSpec {
        id: "npm",
        label: "npm (Node.js)",
        kind: InstallKind::Command,
        os: &["darwin", "linux", "windows"],
        requires_bin: Some("npm"),
        command: Some("npm install -g @openai/codex"),
        notes: None,
        recommended: true,
        exec: Some(InstallExecSpec::Direct {
            bin: "npm",
            args: &["install", "-g", "@openai/codex"],
        }),
    },
    InstallMethodSpec {
        id: "brew",
        label: "Homebrew Cask",
        kind: InstallKind::Command,
        os: &["darwin"],
        requires_bin: Some("brew"),
        command: Some("brew install --cask codex"),
        notes: None,
        recommended: false,
        exec: Some(InstallExecSpec::Direct {
            bin: "brew",
            args: &["install", "--cask", "codex"],
        }),
    },
    InstallMethodSpec {
        id: "curl",
        label: "Official script (curl)",
        kind: InstallKind::Command,
        os: &["darwin", "linux"],
        requires_bin: Some("curl"),
        command: Some("curl -fsSL https://chatgpt.com/codex/install.sh | sh"),
        notes: None,
        recommended: false,
        exec: Some(InstallExecSpec::UnixShellScript(
            "curl -fsSL https://chatgpt.com/codex/install.sh | sh",
        )),
    },
];

const CLINE_INSTALLS: &[InstallMethodSpec] = &[
    InstallMethodSpec {
        id: "npm",
        label: "npm (Node.js)",
        kind: InstallKind::Command,
        os: &["darwin", "linux", "windows"],
        requires_bin: Some("npm"),
        command: Some("npm install -g cline"),
        notes: None,
        recommended: true,
        exec: Some(InstallExecSpec::Direct {
            bin: "npm",
            args: &["install", "-g", "cline"],
        }),
    },
    InstallMethodSpec {
        id: "brew",
        label: "Homebrew",
        kind: InstallKind::Command,
        os: &["darwin"],
        requires_bin: Some("brew"),
        command: Some("brew install cline"),
        notes: None,
        recommended: false,
        exec: Some(InstallExecSpec::Direct {
            bin: "brew",
            args: &["install", "cline"],
        }),
    },
];

const CURSOR_INSTALLS: &[InstallMethodSpec] = &[
    InstallMethodSpec {
        id: "curl",
        label: "Official script (curl)",
        kind: InstallKind::Command,
        os: &["darwin", "linux"],
        requires_bin: Some("curl"),
        command: Some("curl -fsSL https://x.ai/cli/install.sh | bash"),
        notes: None,
        recommended: true,
        exec: Some(InstallExecSpec::UnixShellScript(
            "curl -fsSL https://x.ai/cli/install.sh | bash",
        )),
    },
    InstallMethodSpec {
        id: "powershell",
        label: "Official PowerShell",
        kind: InstallKind::Command,
        os: &["windows"],
        requires_bin: Some("powershell"),
        command: Some("irm https://x.ai/cli/install.ps1 | iex"),
        notes: None,
        recommended: true,
        exec: Some(InstallExecSpec::WindowsPowerShellScript(
            "irm https://x.ai/cli/install.ps1 | iex",
        )),
    },
];

const DEVIN_INSTALLS: &[InstallMethodSpec] = &[
    InstallMethodSpec {
        id: "curl",
        label: "Official script (curl)",
        kind: InstallKind::Command,
        os: &["darwin", "linux"],
        requires_bin: Some("curl"),
        command: Some("curl -fsSL https://cli.devin.ai/install.sh | bash"),
        notes: None,
        recommended: true,
        exec: Some(InstallExecSpec::UnixShellScript(
            "curl -fsSL https://cli.devin.ai/install.sh | bash",
        )),
    },
    InstallMethodSpec {
        id: "brew",
        label: "Homebrew Cask",
        kind: InstallKind::Command,
        os: &["darwin"],
        requires_bin: Some("brew"),
        command: Some("brew install --cask devin-cli"),
        notes: None,
        recommended: false,
        exec: Some(InstallExecSpec::Direct {
            bin: "brew",
            args: &["install", "--cask", "devin-cli"],
        }),
    },
    InstallMethodSpec {
        id: "powershell",
        label: "Official PowerShell",
        kind: InstallKind::Command,
        os: &["windows"],
        requires_bin: Some("powershell"),
        command: Some("irm https://static.devin.ai/cli/setup.ps1 | iex"),
        notes: None,
        recommended: true,
        exec: Some(InstallExecSpec::WindowsPowerShellScript(
            "irm https://static.devin.ai/cli/setup.ps1 | iex",
        )),
    },
];

/// Filters install methods for `agent` to those matching `host_os` and computes availability.
pub fn install_methods_for_agent(
    agent: &AgentType,
    host_os: &str,
    available_tools: &BTreeSet<String>,
) -> Vec<InstallMethod> {
    builtin_install_specs(agent)
        .iter()
        .filter(|spec| os_matches(spec.os, host_os))
        .map(|spec| {
            let (available, unavailable_reason) = if spec.kind == InstallKind::Command {
                match spec.requires_bin {
                    None => (true, None),
                    Some(req) if available_tools.contains(req) => (true, None),
                    Some(req) => (false, Some(unavailable_reason_for_tool(req))),
                }
            } else {
                (false, None)
            };
            InstallMethod {
                id: spec.id.to_string(),
                label: spec.label.to_string(),
                kind: spec.kind,
                os: spec.os.iter().map(|s| (*s).to_string()).collect(),
                requires_bin: spec.requires_bin.map(str::to_string),
                command: spec.command.map(str::to_string),
                notes: spec.notes.map(str::to_string),
                available,
                unavailable_reason,
                recommended: spec.recommended,
            }
        })
        .collect()
}

/// Looks up an executable, OS-compatible allowlisted [`InstallMethodSpec`] by `(agent, method_id)`.
pub fn find_install_method_spec(
    agent: &AgentType,
    method_id: &str,
    host_os: &str,
) -> Result<&'static InstallMethodSpec, AgentInstallError> {
    let specs = builtin_install_specs(agent);
    if specs.is_empty() {
        return Err(AgentInstallError::UnknownAgent(agent.as_str().to_string()));
    }
    let Some(found) = specs
        .iter()
        .find(|spec| spec.id == method_id && os_matches(spec.os, host_os))
    else {
        return Err(AgentInstallError::InvalidMethod {
            agent: agent.as_str().to_string(),
            method_id: method_id.to_string(),
        });
    };
    let valid_exec = found.kind == InstallKind::Command
        && found
            .exec
            .as_ref()
            .is_some_and(|exec| exec.valid_for_os(host_os));
    if !valid_exec {
        return Err(AgentInstallError::InvalidMethod {
            agent: agent.as_str().to_string(),
            method_id: method_id.to_string(),
        });
    }
    Ok(found)
}

/// Standard user-local and package-manager binary directories where CLI tools often live outside `PATH`.
pub fn extra_bin_dirs_for_os(
    host_os: &str,
    home_dir: Option<&Path>,
    env: &BTreeMap<String, String>,
) -> Vec<PathBuf> {
    let target = normalize_os(host_os);
    let mut dirs = Vec::new();

    if let Some(grok_home) = env.get("GROK_HOME").filter(|s| !s.trim().is_empty()) {
        dirs.push(PathBuf::from(grok_home).join("bin"));
    }

    match target.as_str() {
        "macos" => {
            if let Some(home) = home_dir {
                dirs.push(home.join(".grok").join("bin"));
                dirs.push(home.join(".local").join("bin"));
            }
            dirs.push(PathBuf::from("/opt/homebrew/bin"));
            dirs.push(PathBuf::from("/usr/local/bin"));
            if let Some(home) = home_dir {
                dirs.push(home.join(".npm-global").join("bin"));
            }
        }
        "linux" => {
            if let Some(home) = home_dir {
                dirs.push(home.join(".grok").join("bin"));
                dirs.push(home.join(".local").join("bin"));
            }
            dirs.push(PathBuf::from("/usr/local/bin"));
            if let Some(home) = home_dir {
                dirs.push(home.join(".npm-global").join("bin"));
            }
            dirs.push(PathBuf::from("/home/linuxbrew/.linuxbrew/bin"));
        }
        "windows" => {
            if let Some(local_app_data) = env.get("LOCALAPPDATA").filter(|s| !s.trim().is_empty()) {
                dirs.push(PathBuf::from(local_app_data).join("Programs"));
                dirs.push(PathBuf::from(local_app_data).join("Programs").join("devin"));
            }
            if let Some(app_data) = env.get("APPDATA").filter(|s| !s.trim().is_empty()) {
                dirs.push(PathBuf::from(app_data).join("npm"));
            }
            if let Some(home) = home_dir {
                dirs.push(home.join(".grok").join("bin"));
                dirs.push(home.join(".local").join("bin"));
            }
        }
        _ => {}
    }

    let mut seen = BTreeSet::new();
    dirs.into_iter()
        .filter(|d| !d.as_os_str().is_empty() && seen.insert(d.clone()))
        .collect()
}

fn is_executable_file(path: &Path, is_windows: bool) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    if is_windows {
        return true;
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

/// Resolves an executable name across `PATH` and `extra_dirs`.
pub fn resolve_tool_binary(
    name: &str,
    path_var: &str,
    extra_dirs: &[PathBuf],
    host_os: &str,
) -> Option<PathBuf> {
    if name.trim().is_empty() {
        return None;
    }
    let is_windows = normalize_os(host_os) == "windows";
    let sep = if is_windows { ';' } else { ':' };
    let candidates: Vec<String> = if is_windows && !name.contains('.') {
        vec![
            format!("{name}.exe"),
            format!("{name}.cmd"),
            format!("{name}.bat"),
            name.to_string(),
        ]
    } else {
        vec![name.to_string()]
    };

    for dir in path_var.split(sep) {
        let dir = dir.trim();
        if dir.is_empty() {
            continue;
        }
        for cand in &candidates {
            let full = Path::new(dir).join(cand);
            if is_executable_file(&full, is_windows) {
                return Some(full);
            }
        }
    }

    for dir in extra_dirs {
        for cand in &candidates {
            let full = dir.join(cand);
            if is_executable_file(&full, is_windows) {
                return Some(full);
            }
        }
    }

    None
}

/// Detects available package managers and installer runtimes on the current host.
pub fn detect_available_tools_from_env(
    host_os: &str,
    home_dir: Option<&Path>,
    env: &BTreeMap<String, String>,
) -> BTreeSet<String> {
    let target = normalize_os(host_os);
    let tools: &[&str] = if target == "windows" {
        &["npm", "pnpm", "uv", "winget", "powershell", "pwsh"]
    } else {
        &["brew", "npm", "pnpm", "curl", "bash", "uv", "pipx"]
    };

    let path_var = env
        .iter()
        .find(|(k, _)| {
            if target == "windows" {
                k.eq_ignore_ascii_case("PATH")
            } else {
                k.as_str() == "PATH"
            }
        })
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    let extra_dirs = extra_bin_dirs_for_os(&target, home_dir, env);

    let mut found = BTreeSet::new();
    for tool in tools {
        if resolve_tool_binary(tool, path_var, &extra_dirs, &target).is_some() {
            found.insert((*tool).to_string());
        }
    }
    found
}

/// Convenience wrapper inspecting the current process environment and home directory.
pub fn detect_available_tools() -> BTreeSet<String> {
    let env: BTreeMap<String, String> = std::env::vars().collect();
    let home = env
        .get("HOME")
        .or_else(|| env.get("USERPROFILE"))
        .map(PathBuf::from);
    detect_available_tools_from_env(std::env::consts::OS, home.as_deref(), &env)
}

/// Merges `extra_dirs` into `existing_path` without duplicates.
pub fn merge_path_list(existing_path: &str, extra_dirs: &[PathBuf], host_os: &str) -> String {
    let is_windows = normalize_os(host_os) == "windows";
    let sep = if is_windows { ";" } else { ":" };
    let mut parts = Vec::new();
    let mut seen = BTreeSet::new();

    let mut add = |raw: &str| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let key = if is_windows {
            trimmed.to_ascii_lowercase()
        } else {
            trimmed.to_string()
        };
        if seen.insert(key) {
            parts.push(trimmed.to_string());
        }
    };

    for seg in existing_path.split(sep) {
        add(seg);
    }
    for dir in extra_dirs {
        add(&dir.to_string_lossy());
    }

    parts.join(sep)
}

/// Augments an environment map with extra `PATH` entries and non-interactive flags.
pub fn augment_install_env(
    base_env: &BTreeMap<String, String>,
    host_os: &str,
    extra_dirs: &[PathBuf],
) -> BTreeMap<String, String> {
    let is_windows = normalize_os(host_os) == "windows";
    let mut out = BTreeMap::new();
    let mut existing_path = String::new();
    let mut path_key = "PATH".to_string();

    for (k, v) in base_env {
        if (is_windows && k.eq_ignore_ascii_case("PATH")) || k == "PATH" {
            path_key = k.clone();
            existing_path = v.clone();
            continue;
        }
        let is_forced = ["NONINTERACTIVE", "CI", "DEBIAN_FRONTEND"]
            .iter()
            .any(|fk| {
                if is_windows {
                    k.eq_ignore_ascii_case(fk)
                } else {
                    k == fk
                }
            });
        if is_forced {
            continue;
        }
        out.insert(k.clone(), v.clone());
    }

    let merged_path = merge_path_list(&existing_path, extra_dirs, host_os);
    if !merged_path.is_empty() {
        out.insert(path_key, merged_path);
    }
    out.insert("NONINTERACTIVE".to_string(), "1".to_string());
    out.insert("CI".to_string(), "1".to_string());
    out.insert("DEBIAN_FRONTEND".to_string(), "noninteractive".to_string());
    out
}

/// Runs an allowlisted [`InstallExecSpec`] with timeout, combined stdout+stderr line
/// streaming, and Unix process-group termination on timeout.
pub fn run_install_spec<F>(
    spec: &InstallExecSpec,
    host_os: &str,
    env: &BTreeMap<String, String>,
    timeout: Duration,
    on_line: F,
) -> Result<(), AgentInstallError>
where
    F: FnMut(&str) + Send + 'static,
{
    if !spec.valid_for_os(host_os) {
        return Err(AgentInstallError::InvalidMethod {
            agent: String::new(),
            method_id: "exec".to_string(),
        });
    }

    let target = normalize_os(host_os);
    let path_var = env
        .iter()
        .find(|(k, _)| {
            if target == "windows" {
                k.eq_ignore_ascii_case("PATH")
            } else {
                k.as_str() == "PATH"
            }
        })
        .map(|(_, v)| v.as_str())
        .unwrap_or("");

    let (program, args): (String, Vec<String>) = match spec {
        InstallExecSpec::Direct { bin, args } => {
            let resolved = resolve_tool_binary(bin, path_var, &[], &target)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| (*bin).to_string());
            (resolved, args.iter().map(|s| (*s).to_string()).collect())
        }
        InstallExecSpec::UnixShellScript(script) => {
            let resolved = resolve_tool_binary("bash", path_var, &[], &target)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| "bash".to_string());
            (resolved, vec!["-c".to_string(), (*script).to_string()])
        }
        InstallExecSpec::WindowsPowerShellScript(script) => {
            let resolved = resolve_tool_binary("powershell", path_var, &[], &target)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| "powershell".to_string());
            (
                resolved,
                vec![
                    "-NoProfile".to_string(),
                    "-ExecutionPolicy".to_string(),
                    "Bypass".to_string(),
                    "-Command".to_string(),
                    (*script).to_string(),
                ],
            )
        }
    };

    let mut cmd = Command::new(&program);
    cmd.args(&args)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child = cmd
        .spawn()
        .map_err(|err| AgentInstallError::Io(err.to_string()))?;
    let pid = child.id();

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let callback = Arc::new(Mutex::new(on_line));

    let spawn_reader = |reader: Box<dyn Read + Send>, cb: Arc<Mutex<F>>| {
        thread::spawn(move || {
            let mut br = BufReader::with_capacity(16 * 1024, reader);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match br.read_until(b'\n', &mut buf) {
                    Ok(0) => break,
                    Ok(_) => {
                        while matches!(buf.last(), Some(b'\n' | b'\r')) {
                            buf.pop();
                        }
                        let line = String::from_utf8_lossy(&buf);
                        if let Ok(mut guard) = cb.lock() {
                            guard(&line);
                        }
                    }
                    Err(_) => break,
                }
            }
        })
    };

    let stdout_handle = stdout.map(|s| spawn_reader(Box::new(s), Arc::clone(&callback)));
    let stderr_handle = stderr.map(|s| spawn_reader(Box::new(s), Arc::clone(&callback)));

    let effective_timeout = if timeout.is_zero() {
        DEFAULT_INSTALL_TIMEOUT
    } else {
        timeout
    };
    let deadline = Instant::now() + effective_timeout;

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    kill_process_group(pid, &mut child);
                    let _ = child.wait();
                    if let Some(h) = stdout_handle {
                        let _ = h.join();
                    }
                    if let Some(h) = stderr_handle {
                        let _ = h.join();
                    }
                    return Err(AgentInstallError::TimedOut(effective_timeout));
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(err) => {
                kill_process_group(pid, &mut child);
                if let Some(h) = stdout_handle {
                    let _ = h.join();
                }
                if let Some(h) = stderr_handle {
                    let _ = h.join();
                }
                return Err(AgentInstallError::Io(err.to_string()));
            }
        }
    };

    if let Some(h) = stdout_handle {
        let _ = h.join();
    }
    if let Some(h) = stderr_handle {
        let _ = h.join();
    }

    if status.success() {
        Ok(())
    } else {
        Err(AgentInstallError::ExitFailure {
            code: status.code(),
            message: format!("process exited with {status}"),
        })
    }
}

fn kill_process_group(pid: u32, child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-KILL", &format!("-{pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
}

/// Returns current wall-clock time in Unix milliseconds.
pub fn current_time_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coding_agents::INTEGRATED_CODING_AGENTS;

    #[test]
    fn builtin_catalog_covers_all_integrated_agents() {
        for agent in INTEGRATED_CODING_AGENTS {
            let specs = builtin_install_specs(&agent);
            assert!(
                !specs.is_empty(),
                "expected install methods for {}",
                agent.as_str()
            );
            assert!(
                post_install_notes(&agent).is_some(),
                "expected post-install notes for {}",
                agent.as_str()
            );
        }
    }

    #[test]
    fn install_methods_filter_by_os_and_tool_availability() {
        let tools = BTreeSet::from(["curl".to_string()]);
        let mac_methods = install_methods_for_agent(&AgentType::OpenCode, "macos", &tools);
        let ids: Vec<&str> = mac_methods.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["brew", "curl", "npm"]);

        let brew = mac_methods.iter().find(|m| m.id == "brew").unwrap();
        assert!(!brew.available);
        assert_eq!(
            brew.unavailable_reason.as_deref(),
            Some("Install brew first")
        );

        let curl = mac_methods.iter().find(|m| m.id == "curl").unwrap();
        assert!(curl.available);
        assert!(curl.unavailable_reason.is_none());

        let npm = mac_methods.iter().find(|m| m.id == "npm").unwrap();
        assert!(!npm.available);
        assert_eq!(
            npm.unavailable_reason.as_deref(),
            Some("Install npm (Node.js) first")
        );

        let linux_methods = install_methods_for_agent(&AgentType::OpenCode, "linux", &tools);
        let linux_ids: Vec<&str> = linux_methods.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(linux_ids, vec!["curl", "npm"]);

        let win_methods = install_methods_for_agent(&AgentType::OpenCode, "windows", &tools);
        let win_ids: Vec<&str> = win_methods.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(win_ids, vec!["powershell", "npm"]);
    }

    #[test]
    fn find_install_method_spec_rejects_manual_wrong_os_and_unknown() {
        assert!(matches!(
            find_install_method_spec(&AgentType::Antigravity, "manual-desktop", "macos"),
            Err(AgentInstallError::InvalidMethod { .. })
        ));
        assert!(matches!(
            find_install_method_spec(&AgentType::OpenCode, "powershell", "macos"),
            Err(AgentInstallError::InvalidMethod { .. })
        ));
        assert!(matches!(
            find_install_method_spec(&AgentType::Other("bogus".to_string()), "brew", "macos"),
            Err(AgentInstallError::UnknownAgent(_))
        ));

        let spec = find_install_method_spec(&AgentType::Codex, "npm", "darwin").unwrap();
        assert_eq!(spec.id, "npm");
        assert!(spec.exec.is_some());
    }

    #[test]
    fn tail_log_buffer_truncates_on_utf8_boundary_with_prefix() {
        let mut buf = TailLogBuffer::new(40);
        buf.append_line("first line is quite long and will drop");
        buf.append_line("tiếng Việt cuối");
        let out = buf.as_string();
        assert!(buf.is_truncated());
        assert!(out.starts_with(LOG_TRUNCATED_PREFIX));
        assert!(out.len() <= 40);
        assert!(out.ends_with("cuối"));
    }

    #[test]
    fn augment_install_env_forces_noninteractive_and_dedupes_path() {
        let base = BTreeMap::from([
            ("PATH".to_string(), "/usr/bin:/opt/homebrew/bin".to_string()),
            ("CI".to_string(), "0".to_string()),
            ("FOO".to_string(), "bar".to_string()),
        ]);
        let extra = vec![
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/Users/test/.local/bin"),
        ];
        let out = augment_install_env(&base, "macos", &extra);
        assert_eq!(out.get("NONINTERACTIVE").map(String::as_str), Some("1"));
        assert_eq!(out.get("CI").map(String::as_str), Some("1"));
        assert_eq!(
            out.get("DEBIAN_FRONTEND").map(String::as_str),
            Some("noninteractive")
        );
        assert_eq!(out.get("FOO").map(String::as_str), Some("bar"));
        assert_eq!(
            out.get("PATH").map(String::as_str),
            Some("/usr/bin:/opt/homebrew/bin:/Users/test/.local/bin")
        );
    }

    #[cfg(unix)]
    #[test]
    fn run_install_spec_streams_stdout_and_stderr_and_handles_failure() {
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&lines);
        let env = BTreeMap::from([("PATH".to_string(), "/bin:/usr/bin".to_string())]);
        let spec = InstallExecSpec::UnixShellScript("echo hello; echo oops >&2");

        run_install_spec(&spec, "macos", &env, Duration::from_secs(5), move |line| {
            sink.lock().unwrap().push(line.to_string());
        })
        .expect("shell script should succeed");

        let captured = lines.lock().unwrap().clone();
        assert!(captured.iter().any(|l| l == "hello"));
        assert!(captured.iter().any(|l| l == "oops"));

        let fail_spec = InstallExecSpec::UnixShellScript("exit 7");
        let err = run_install_spec(&fail_spec, "macos", &env, Duration::from_secs(5), |_| {})
            .expect_err("non-zero exit should error");
        assert!(matches!(
            err,
            AgentInstallError::ExitFailure { code: Some(7), .. }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn run_install_spec_enforces_timeout() {
        let env = BTreeMap::from([("PATH".to_string(), "/bin:/usr/bin".to_string())]);
        let spec = InstallExecSpec::UnixShellScript("sleep 10");
        let err = run_install_spec(&spec, "macos", &env, Duration::from_millis(120), |_| {})
            .expect_err("sleep should time out");
        assert!(matches!(err, AgentInstallError::TimedOut(_)));
    }
}
