use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Environment variable that disables login-shell `PATH` hydration when truthy.
pub const SKIP_SHELL_ENV_VAR: &str = "AGENT_DESK_SKIP_SHELL_ENV";

/// Default maximum wait duration for probing a user's login shell.
pub const DEFAULT_SHELL_PROBE_TIMEOUT: Duration = Duration::from_millis(2500);

const PATH_MARKER_START: &str = "__AGENT_DESK_PATH_START__";
const PATH_MARKER_END: &str = "__AGENT_DESK_PATH_END__";
const SYSTEM_ONLY_PATH_ENTRIES: &[&str] = &["/usr/bin", "/bin", "/usr/sbin", "/sbin"];
const MAX_PROBE_STDOUT_BYTES: usize = 512 * 1024;

/// Returns `true` when GUI `PATH` hydration should run.
///
/// Skips hydration if [`SKIP_SHELL_ENV_VAR`] is set to a truthy value (`1`,
/// `true`, `yes`, `on`) or if launched from a terminal that already carries a
/// non-system `PATH` entry.
pub fn should_hydrate_shell_path(
    stdin_is_terminal: bool,
    skip_env: Option<&str>,
    current_path: Option<&str>,
) -> bool {
    if skip_env.is_some_and(is_truthy_flag) {
        return false;
    }

    if stdin_is_terminal && has_non_system_path_entry(current_path) {
        return false;
    }

    true
}

fn is_truthy_flag(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn has_non_system_path_entry(current_path: Option<&str>) -> bool {
    current_path.is_some_and(|path| {
        path.split(':')
            .filter(|entry| !entry.is_empty())
            .any(|entry| !SYSTEM_ONLY_PATH_ENTRIES.contains(&entry))
    })
}

/// Builds the interactive login-shell invocation used to print `$PATH`.
pub fn shell_probe_command(shell_path: Option<&str>) -> (PathBuf, Vec<String>) {
    let trimmed = shell_path.map(str::trim).filter(|s| !s.is_empty());
    let basename = trimmed
        .and_then(|raw| Path::new(raw).file_name())
        .and_then(|name| name.to_str());

    let (bin, script) = match (trimmed, basename) {
        (Some(raw), Some("zsh" | "bash" | "sh" | "ksh")) => (
            PathBuf::from(raw),
            format!("printf '{PATH_MARKER_START}%s{PATH_MARKER_END}' \"$PATH\""),
        ),
        (Some(raw), Some("fish")) => (
            PathBuf::from(raw),
            format!("printf '{PATH_MARKER_START}%s{PATH_MARKER_END}' (string join ':' $PATH)"),
        ),
        _ => (
            PathBuf::from("/bin/zsh"),
            format!("printf '{PATH_MARKER_START}%s{PATH_MARKER_END}' \"$PATH\""),
        ),
    };

    (
        bin,
        vec!["-l".to_string(), "-i".to_string(), "-c".to_string(), script],
    )
}

/// Extracts the `PATH` value enclosed by the last marker pair in `stdout`.
pub fn extract_marked_path(stdout: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(stdout);
    let end_idx = text.rfind(PATH_MARKER_END)?;
    let before_end = &text[..end_idx];
    let start_idx = before_end.rfind(PATH_MARKER_START)?;
    let value = before_end[start_idx + PATH_MARKER_START.len()..].trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

/// Returns existing standard macOS user/Homebrew binary directories.
pub fn default_macos_fallback_dirs(home_dir: &Path) -> Vec<PathBuf> {
    let candidates = [
        home_dir.join(".local/bin"),
        home_dir.join(".cargo/bin"),
        home_dir.join(".volta/bin"),
        home_dir.join(".bun/bin"),
        home_dir.join(".npm-global/bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/opt/homebrew/sbin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/local/sbin"),
    ];
    candidates.into_iter().filter(|dir| dir.is_dir()).collect()
}

/// Merges `probed`, `existing`, and `fallbacks` into a deduplicated `PATH` string.
pub fn merge_path_entries(
    probed: Option<&str>,
    existing: Option<&str>,
    fallbacks: &[PathBuf],
) -> String {
    let mut seen = HashSet::new();
    let mut merged = Vec::new();

    let mut push_entry = |entry: &str| {
        if !entry.is_empty() && seen.insert(entry.to_string()) {
            merged.push(entry.to_string());
        }
    };

    if let Some(raw) = probed {
        for entry in raw.split(':') {
            push_entry(entry);
        }
    }
    if let Some(raw) = existing {
        for entry in raw.split(':') {
            push_entry(entry);
        }
    }
    for dir in fallbacks {
        let entry = dir.to_string_lossy();
        push_entry(entry.as_ref());
    }

    merged.join(":")
}

fn spawn_stdout_reader(mut reader: impl std::io::Read + Send + 'static) -> JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.len() > MAX_PROBE_STDOUT_BYTES {
                        let excess = buf.len().saturating_sub(MAX_PROBE_STDOUT_BYTES);
                        buf.drain(..excess);
                    }
                }
            }
        }
        buf
    })
}

fn kill_process_group(pid: u32) {
    #[cfg(unix)]
    {
        if let Ok(pgid) = libc::pid_t::try_from(pid)
            && pgid > 0
        {
            // SAFETY: `pid` is the leader PID of the child's isolated process
            // group created via `CommandExt::process_group(0)`.
            unsafe {
                let _ = libc::killpg(pgid, libc::SIGKILL);
            }
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

fn probe_command_with_timeout(
    program: &Path,
    args: &[String],
    timeout: Duration,
) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0);
    }

    let mut child = cmd.spawn().ok()?;
    let pid = child.id();
    let reader_handle = child.stdout.take().map(spawn_stdout_reader);
    let deadline = Instant::now() + timeout;

    let completed = loop {
        match child.try_wait() {
            Ok(Some(_status)) => break true,
            Ok(None) => {
                if Instant::now() >= deadline {
                    kill_process_group(pid);
                    let _ = child.kill();
                    let _ = child.wait();
                    break false;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                kill_process_group(pid);
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };

    let stdout = reader_handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();

    if !completed {
        return None;
    }

    extract_marked_path(&stdout)
}

/// Probes the user's login shell for its `PATH` up to `timeout`.
pub fn probe_login_shell_path(shell_path: Option<&str>, timeout: Duration) -> Option<String> {
    let (program, args) = shell_probe_command(shell_path);
    probe_command_with_timeout(&program, &args, timeout)
}

/// Resolves an updated `PATH` for GUI launches, or `None` if hydration is skipped.
pub fn resolve_gui_shell_path(
    home_dir: &Path,
    stdin_is_terminal: bool,
    skip_env: Option<&str>,
    shell_path: Option<&str>,
    current_path: Option<&str>,
) -> Option<String> {
    if !should_hydrate_shell_path(stdin_is_terminal, skip_env, current_path) {
        return None;
    }

    let probed = probe_login_shell_path(shell_path, DEFAULT_SHELL_PROBE_TIMEOUT);
    let fallbacks = default_macos_fallback_dirs(home_dir);
    let merged = merge_path_entries(probed.as_deref(), current_path, &fallbacks);
    if merged.is_empty() {
        None
    } else {
        Some(merged)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn should_hydrate_skips_when_opt_out_or_rich_terminal_path() {
        assert!(!should_hydrate_shell_path(
            false,
            Some("1"),
            Some("/usr/bin:/bin")
        ));
        assert!(!should_hydrate_shell_path(
            false,
            Some("true"),
            Some("/usr/bin:/bin")
        ));
        assert!(!should_hydrate_shell_path(
            true,
            None,
            Some("/opt/homebrew/bin:/usr/bin:/bin")
        ));
        assert!(should_hydrate_shell_path(
            false,
            None,
            Some("/usr/bin:/bin:/usr/sbin:/sbin")
        ));
        assert!(should_hydrate_shell_path(
            true,
            None,
            Some("/usr/bin:/bin:/usr/sbin:/sbin")
        ));
        assert!(should_hydrate_shell_path(false, None, None));
    }

    #[test]
    fn shell_probe_command_handles_zsh_bash_fish_and_unknown() {
        let (zsh_bin, zsh_args) = shell_probe_command(Some("/bin/zsh"));
        assert_eq!(zsh_bin, PathBuf::from("/bin/zsh"));
        assert_eq!(&zsh_args[..2], &["-l", "-i"]);
        assert!(zsh_args[3].contains("\"$PATH\""));

        let (fish_bin, fish_args) = shell_probe_command(Some("/opt/homebrew/bin/fish"));
        assert_eq!(fish_bin, PathBuf::from("/opt/homebrew/bin/fish"));
        assert!(fish_args[3].contains("string join ':' $PATH"));

        let (fallback_bin, _) = shell_probe_command(Some("/usr/bin/tcsh"));
        assert_eq!(fallback_bin, PathBuf::from("/bin/zsh"));
    }

    #[test]
    fn extract_marked_path_ignores_motd_and_uses_last_marker_pair() {
        let noisy = b"Welcome to zsh!\n__AGENT_DESK_PATH_START__/old__AGENT_DESK_PATH_END__\n\
                      banner\n__AGENT_DESK_PATH_START__/opt/homebrew/bin:/usr/bin\n__AGENT_DESK_PATH_END__\nbye";
        assert_eq!(
            extract_marked_path(noisy).as_deref(),
            Some("/opt/homebrew/bin:/usr/bin")
        );
        assert_eq!(extract_marked_path(b"no markers here"), None);
        assert_eq!(
            extract_marked_path(b"__AGENT_DESK_PATH_START__   \n__AGENT_DESK_PATH_END__"),
            None
        );
    }

    #[test]
    fn merge_path_entries_preserves_priority_and_deduplicates() {
        let merged = merge_path_entries(
            Some("/Users/u/.nvm/bin:/opt/homebrew/bin:"),
            Some("/usr/bin:/opt/homebrew/bin:/bin"),
            &[
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/Users/u/.local/bin"),
            ],
        );
        assert_eq!(
            merged,
            "/Users/u/.nvm/bin:/opt/homebrew/bin:/usr/bin:/bin:/Users/u/.local/bin"
        );
    }

    #[test]
    fn probe_command_timeout_kills_hanging_shell_quickly() {
        let start = std::time::Instant::now();
        let res = probe_command_with_timeout(
            Path::new("/bin/sh"),
            &["-c".to_string(), "sleep 30".to_string()],
            Duration::from_millis(150),
        );
        assert_eq!(res, None);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn default_macos_fallback_dirs_filters_to_existing_dirs() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let fake_home = std::env::temp_dir().join(format!("agent-desk-shell-env-{unique}"));
        let local_bin = fake_home.join(".local/bin");
        let cargo_bin = fake_home.join(".cargo/bin");
        fs::create_dir_all(&local_bin).expect("create .local/bin");
        fs::create_dir_all(&cargo_bin).expect("create .cargo/bin");

        let dirs = default_macos_fallback_dirs(&fake_home);
        assert!(dirs.contains(&local_bin));
        assert!(dirs.contains(&cargo_bin));
        assert!(!dirs.contains(&fake_home.join(".volta/bin")));

        let _ = fs::remove_dir_all(&fake_home);
    }

    #[test]
    fn resolve_gui_shell_path_respects_opt_out_and_hydrates_stripped_path() {
        let fake_home = PathBuf::from("/nonexistent-agent-desk-home");
        assert_eq!(
            resolve_gui_shell_path(
                &fake_home,
                false,
                Some("1"),
                Some("/bin/sh"),
                Some("/usr/bin:/bin")
            ),
            None
        );

        let hydrated = resolve_gui_shell_path(
            &fake_home,
            false,
            None,
            Some("/bin/sh"),
            Some("/usr/bin:/bin:/usr/sbin:/sbin"),
        )
        .expect("stripped path should hydrate");
        assert!(hydrated.contains("/usr/bin"));
        assert!(hydrated.contains("/bin"));
    }
}
