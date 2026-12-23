# Coding Agent Local CLI Auto-Installation — Design Spec

**Date:** 2026-12-23
**Branch:** `feat/coding-agent-cli-install`
**Reference:** `../agent-manager/internal/codingagents/{catalog.go,detect.go,installer.go,manager.go,proc_unix.go}`

## 1. Goal

Port local CLI auto-installation from the Go `agent-manager` server into `agent-desk-with-rust` for the 6 integrated coding agents shown in **Settings → Coding Agents** (`Antigravity`, `OpenCode`, `Codex`, `Cline`, `Grok Build` / `Cursor`, `Devin`), replacing the placeholder notice banner.

## 2. Scope

### In Scope
- Compiled-in, allowlisted install catalog (`crates/core/src/coding_agent_install.rs`) matching Go's `builtinCatalog` for the 6 integrated coding agents.
- Host package-manager / installer tool detection (`brew`, `npm`, `pnpm`, `curl`, `bash`, `uv`, `pipx` on Unix; `npm`, `pnpm`, `uv`, `winget`, `powershell`, `pwsh` on Windows) including extra user-local bin dirs (`~/.grok/bin`, `~/.local/bin`, `/opt/homebrew/bin`, `/usr/local/bin`, `~/.npm-global/bin`).
- Safe, non-interactive command execution with:
  - Allowlist-only lookup by `(agent, method_id, host_os)`.
  - Augmented `PATH` and forced non-interactive env (`NONINTERACTIVE=1`, `CI=1`, `DEBIAN_FRONTEND=noninteractive`).
  - Line-by-line combined stdout/stderr streaming into a UTF-8-safe `TailLogBuffer` (32 KiB cap with `...(truncated)\n` prefix).
  - Timeout enforcement (default 5 minutes) and Unix process-group kill on timeout/cancel.
- App state (`crates/app/src/state.rs`) tracking:
  - `available_install_tools: BTreeSet<String>`
  - `agent_install_states: BTreeMap<String, InstallState>`
  - `expanded_install_agent: Option<AgentType>`
- App view (`crates/app/src/view.rs` & `crates/app/src/remote_access_view.rs`):
  - Detect available tools on startup and during `Refresh All`.
  - Start background install job when clicking an available install method button.
  - Stream log updates to UI (throttled ~250ms) without blocking GPUI render thread.
  - On install success, automatically re-scan agent discovery status/models and refresh quotas if quota-capable and enabled.
  - Render inline install options (method buttons, copyable command, unavailable reason, manual notes for Antigravity) and collapsible/live install log box.
  - Remove the placeholder "not yet ported" warning banner.

### Out of Scope
- `catalog_only` agents (`claude-code`, `gemini-cli`) since Settings → Coding Agents currently lists only `INTEGRATED_CODING_AGENTS`.
- Mobile PWA HTTP endpoints (can be added later in `agent-desk-server` if needed).

## 3. Architecture & Dependency Boundaries

- **`crates/core/src/coding_agent_install.rs`** (no `gpui`, no HTTP):
  - Pure types: `InstallKind`, `InstallPhase`, `InstallMethod`, `InstallExecSpec`, `InstallMethodSpec`, `InstallState`, `AgentInstallError`, `TailLogBuffer`.
  - Functions:
    - `extra_bin_dirs_for_os(host_os, home_dir, env)`
    - `detect_available_tools(host_os, home_dir, env)`
    - `install_methods_for_agent(agent, host_os, available_tools)`
    - `find_install_method_spec(agent, method_id, host_os)`
    - `post_install_notes(agent)`
    - `augment_install_env(base_env, host_os, extra_dirs)`
    - `run_install_spec(spec, host_os, env, timeout, on_line)`
- **`crates/app`**:
  - `state.rs`: pure state fields + helpers (`available_install_tools`, `agent_install_states`, `install_state_for`, `apply_install_state`, `is_agent_installing`).
  - `view.rs`: background spawn helper `handle_install_agent_cli(agent, method_id, cx)` and `handle_refresh_install_tools` wired into model discovery refresh.
  - `remote_access_view.rs`: render **Install** button / method panel, Antigravity manual note, live status + log output, and remove old banner.

## 4. Safety Invariants

1. Never execute arbitrary command strings from UI/user input — only allowlisted `InstallExecSpec` entries looked up by `(agent, method_id, host_os)`.
2. Reject manual-only methods (`InstallKind::Manual`) and unavailable methods (missing `requires_bin`).
3. Prevent concurrent installs of the same agent (`InstallPhase::Installing`).
4. Bound log memory to 32 KiB with UTF-8 boundary-safe truncation.
5. Kill the entire process group on Unix when an install times out.
