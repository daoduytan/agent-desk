use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::settings_store::SettingsStore;

use super::models::{
    MAX_SCRIPT_OUTPUT_BYTES, ScriptError, ScriptRunRequest, ScriptRunResult, ScriptRunStatus,
    normalize_timeout_secs, now_rfc3339,
};
use super::store::get_script;

const POLL_INTERVAL: Duration = Duration::from_millis(25);
const READ_CHUNK_BYTES: usize = 8 * 1024;

struct TailCapture {
    bytes: Vec<u8>,
    truncated: bool,
}

fn read_stream_tail<R: Read>(mut reader: R, max_bytes: usize) -> TailCapture {
    let mut buf = Vec::new();
    let mut chunk = [0u8; READ_CHUNK_BYTES];
    let mut truncated = false;

    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let incoming = &chunk[..n];
                if max_bytes == 0 {
                    truncated = true;
                    continue;
                }
                if incoming.len() >= max_bytes {
                    truncated = truncated || !buf.is_empty() || incoming.len() > max_bytes;
                    buf.clear();
                    buf.extend_from_slice(&incoming[incoming.len() - max_bytes..]);
                } else {
                    let overflow = buf
                        .len()
                        .saturating_add(incoming.len())
                        .saturating_sub(max_bytes);
                    if overflow > 0 {
                        truncated = true;
                        buf.drain(..overflow);
                    }
                    buf.extend_from_slice(incoming);
                }
            }
            Err(_) => break,
        }
    }

    TailCapture {
        bytes: buf,
        truncated,
    }
}

/// Resolves a Workflow/Automation script reference (`script_id` or inline `command_override`)
/// into a concrete [`ScriptRunRequest`] and display name.
pub fn resolve_script_request(
    store: &SettingsStore,
    script_id: &str,
    command_override: &str,
    cwd: &Path,
    timeout_override: Option<u64>,
) -> Result<(ScriptRunRequest, String), ScriptError> {
    let trimmed_id = script_id.trim();
    let trimmed_override = command_override.trim();

    if !trimmed_override.is_empty() {
        let (env, name, base_timeout) = if !trimmed_id.is_empty() {
            match get_script(store, trimmed_id)? {
                Some(def) => (def.env, def.name, def.timeout_secs),
                None => (BTreeMap::new(), "Inline script".to_string(), 0),
            }
        } else {
            (BTreeMap::new(), "Inline script".to_string(), 0)
        };
        let timeout_secs = normalize_timeout_secs(timeout_override.unwrap_or(base_timeout));
        let req = ScriptRunRequest {
            script_id: if trimmed_id.is_empty() {
                None
            } else {
                Some(trimmed_id.to_string())
            },
            command_override: Some(trimmed_override.to_string()),
            cwd: cwd.to_path_buf(),
            timeout_secs,
            extra_env: env,
        };
        return Ok((req, name));
    }

    if trimmed_id.is_empty() {
        return Err(ScriptError::InvalidInput(
            "either script_id or script_command must be provided".to_string(),
        ));
    }

    let def = get_script(store, trimmed_id)?
        .ok_or_else(|| ScriptError::NotFound(trimmed_id.to_string()))?;
    let timeout_secs = normalize_timeout_secs(timeout_override.unwrap_or(def.timeout_secs));
    let req = ScriptRunRequest {
        script_id: Some(def.id),
        command_override: Some(def.command),
        cwd: cwd.to_path_buf(),
        timeout_secs,
        extra_env: def.env,
    };
    Ok((req, def.name))
}

/// Executes a shell command via `sh -c` with timeout enforcement and bounded tail capture.
///
/// This function is synchronous and performs blocking waits; call it from a background thread
/// without holding application or engine mutexes.
pub fn run_script(req: &ScriptRunRequest) -> ScriptRunResult {
    let started_at = now_rfc3339();
    let start_instant = Instant::now();
    let script_id = req.script_id.clone().unwrap_or_default();
    let cwd_display = req.cwd.display().to_string();
    let command = req
        .command_override
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .to_string();

    if command.is_empty() {
        return ScriptRunResult {
            script_id,
            command,
            cwd: cwd_display,
            status: ScriptRunStatus::SpawnError,
            exit_code: None,
            stdout: String::new(),
            stderr: "script command is empty".to_string(),
            truncated: false,
            duration_ms: 0,
            started_at,
            finished_at: now_rfc3339(),
        };
    }

    let timeout = Duration::from_secs(normalize_timeout_secs(req.timeout_secs));
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(&command)
        .current_dir(&req.cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .envs(&req.extra_env);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            return ScriptRunResult {
                script_id,
                command,
                cwd: cwd_display,
                status: ScriptRunStatus::SpawnError,
                exit_code: None,
                stdout: String::new(),
                stderr: format!("failed to spawn script: {err}"),
                truncated: false,
                duration_ms: u64::try_from(start_instant.elapsed().as_millis()).unwrap_or(u64::MAX),
                started_at,
                finished_at: now_rfc3339(),
            };
        }
    };

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_handle = thread::spawn(move || {
        stdout_pipe
            .map(|p| read_stream_tail(p, MAX_SCRIPT_OUTPUT_BYTES))
            .unwrap_or(TailCapture {
                bytes: Vec::new(),
                truncated: false,
            })
    });
    let stderr_handle = thread::spawn(move || {
        stderr_pipe
            .map(|p| read_stream_tail(p, MAX_SCRIPT_OUTPUT_BYTES))
            .unwrap_or(TailCapture {
                bytes: Vec::new(),
                truncated: false,
            })
    });

    let deadline = start_instant + timeout;
    let mut timed_out = false;
    let exit_status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(POLL_INTERVAL);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };

    let stdout_cap = stdout_handle.join().unwrap_or(TailCapture {
        bytes: Vec::new(),
        truncated: false,
    });
    let stderr_cap = stderr_handle.join().unwrap_or(TailCapture {
        bytes: Vec::new(),
        truncated: false,
    });

    let status = if timed_out {
        ScriptRunStatus::TimedOut
    } else if let Some(s) = exit_status {
        if s.success() {
            ScriptRunStatus::Succeeded
        } else {
            ScriptRunStatus::Failed
        }
    } else {
        ScriptRunStatus::Failed
    };

    let mut stderr = String::from_utf8_lossy(&stderr_cap.bytes).into_owned();
    if timed_out && !stderr.contains("timed out") {
        if !stderr.is_empty() && !stderr.ends_with('\n') {
            stderr.push('\n');
        }
        stderr.push_str(&format!(
            "script timed out after {}s and was terminated",
            timeout.as_secs()
        ));
    }

    ScriptRunResult {
        script_id,
        command,
        cwd: cwd_display,
        status,
        exit_code: exit_status.and_then(|s| s.code()),
        stdout: String::from_utf8_lossy(&stdout_cap.bytes).into_owned(),
        stderr,
        truncated: stdout_cap.truncated || stderr_cap.truncated,
        duration_ms: u64::try_from(start_instant.elapsed().as_millis()).unwrap_or(u64::MAX),
        started_at,
        finished_at: now_rfc3339(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("agent-desk-runner-{label}-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn run_script_succeeds_and_captures_stdout() {
        let cwd = temp_dir("ok");
        let res = run_script(&ScriptRunRequest {
            command_override: Some("printf 'ok'".to_string()),
            cwd: cwd.clone(),
            timeout_secs: 5,
            ..Default::default()
        });
        assert_eq!(res.status, ScriptRunStatus::Succeeded);
        assert!(res.is_success());
        assert_eq!(res.exit_code, Some(0));
        assert_eq!(res.stdout, "ok");
        assert!(!res.truncated);
        let _ = std::fs::remove_dir_all(&cwd);
    }

    #[test]
    fn run_script_failure_captures_exit_code_and_stderr() {
        let cwd = temp_dir("fail");
        let res = run_script(&ScriptRunRequest {
            command_override: Some("echo boom >&2; exit 7".to_string()),
            cwd: cwd.clone(),
            timeout_secs: 5,
            ..Default::default()
        });
        assert_eq!(res.status, ScriptRunStatus::Failed);
        assert!(!res.is_success());
        assert_eq!(res.exit_code, Some(7));
        assert!(res.stderr.contains("boom"));
        let _ = std::fs::remove_dir_all(&cwd);
    }

    #[test]
    fn run_script_timeout_kills_process() {
        let cwd = temp_dir("timeout");
        let start = Instant::now();
        let res = run_script(&ScriptRunRequest {
            command_override: Some("sleep 10".to_string()),
            cwd: cwd.clone(),
            timeout_secs: 1,
            ..Default::default()
        });
        assert_eq!(res.status, ScriptRunStatus::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(4));
        assert!(res.stderr.contains("timed out"));
        let _ = std::fs::remove_dir_all(&cwd);
    }

    #[test]
    fn run_script_caps_large_output_and_keeps_tail() {
        let cwd = temp_dir("large");
        let cmd = "i=0; while [ $i -lt 4000 ]; do printf '0123456789012345678901234567890123456789\\n'; printf 'err-012345678901234567890123456789012345\\n' >&2; i=$((i+1)); done; printf 'MARKER_END'";
        let res = run_script(&ScriptRunRequest {
            command_override: Some(cmd.to_string()),
            cwd: cwd.clone(),
            timeout_secs: 10,
            ..Default::default()
        });
        assert_eq!(res.status, ScriptRunStatus::Succeeded);
        assert!(res.truncated);
        assert!(res.stdout.len() <= MAX_SCRIPT_OUTPUT_BYTES);
        assert!(res.stderr.len() <= MAX_SCRIPT_OUTPUT_BYTES);
        assert!(res.stdout.ends_with("MARKER_END"));
        let _ = std::fs::remove_dir_all(&cwd);
    }

    #[test]
    fn run_script_handles_invalid_utf8_without_panic() {
        let cwd = temp_dir("utf8");
        let res = run_script(&ScriptRunRequest {
            command_override: Some("printf '\\377\\376ok'".to_string()),
            cwd: cwd.clone(),
            timeout_secs: 5,
            ..Default::default()
        });
        assert_eq!(res.status, ScriptRunStatus::Succeeded);
        assert!(res.stdout.contains("ok"));
        let _ = std::fs::remove_dir_all(&cwd);
    }

    #[test]
    fn run_script_invalid_cwd_returns_spawn_error() {
        let res = run_script(&ScriptRunRequest {
            command_override: Some("echo hi".to_string()),
            cwd: PathBuf::from("/nonexistent-agent-desk-dir-12345"),
            timeout_secs: 5,
            ..Default::default()
        });
        assert_eq!(res.status, ScriptRunStatus::SpawnError);
        assert_eq!(res.exit_code, None);
    }

    #[test]
    fn resolve_script_request_missing_id_returns_error() {
        let dir = temp_dir("resolve");
        let store = SettingsStore::open(dir.join("state.db")).unwrap();
        let err = resolve_script_request(&store, "scr_missing", "", &dir, None).unwrap_err();
        assert!(matches!(err, ScriptError::NotFound(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
