# Design Spec: Fix `hub.db` Polling Write Storm & `AcpProcess::close` Shutdown Hang

**Date:** 2026-12-30  
**Branch:** `fix/stability-hub-db-and-shutdown`

## Problem Statement

macOS DiagnosticReports from 2026-12-29 and 2026-12-30 revealed two severe runtime issues in `agent-desk` contributing to system resource exhaustion on an 8 GB Mac mini M1:

1. **Excessive disk writes (~2.15 GB / 360 s) & `hub.db` contention** (`agent-desk_2026-12-29-151004_daos-Mac-mini.diag`):
   - `LsPermissionManager::poll_once` runs every 2 seconds and calls `load_effective_session_agent_meta` → `load_hub_session_agent_meta` for every multi-agent Antigravity session.
   - `load_hub_session_agent_meta` opens and closes the 210 MB WAL-mode `~/.agent-manager/hub.db` on every single call with no caching, repeatedly touching `hub.db-shm` (`walIndexPageRealloc` / `pwrite`).
2. **Shutdown / Quit hang (17 s – 414 s)** (`agent-desk_2026-12-29-105555.hang`, `142249.hang`, `142758.hang`):
   - On macOS `will_terminate`, `AgentRuntime::shutdown` → `AcpManager::shutdown` → `AcpProcess::close` calls `join_handle_if_not_current`, which performs an unbounded `JoinHandle::join()`.
   - If a child/grandchild process keeps stdout open or hangs, the main thread blocks indefinitely and stalls app exit / macOS shutdown.

## Solution

### 1. Fingerprint-keyed in-memory cache for `hub.db` `session_agent_meta` (`crates/core/src/hub_reader.rs`)
- Add a lightweight `Mutex<HashMap<PathBuf, CachedHubAgentMetas>>` cache keyed by canonical/raw DB path.
- Store a `DbFileFingerprint` capturing `(len, modified)` for both `<db_path>` and `<db_path>-wal`.
- On cache hit (fingerprint matches), return the cloned `Option<SessionAgentMeta>` directly without opening SQLite.
- On cache miss (first load or file changed), open `hub.db` read-only **once**, load all `session_agent_meta` rows (only ~252 rows in practice), store them in the cache, and serve subsequent lookups from memory.
- Also serve `load_hub_peer_owners` from the same cached map to avoid redundant full scans.
- On corrupt JSON for a single row during `load_hub_session_agent_meta`, preserve the existing `CoreError::Parse` behavior for that session ID while still caching valid rows (store `Result<SessionAgentMeta, String>` or raw JSON strings per row — storing raw `String` preserves exact per-session error semantics and keeps memory tiny!).

### 2. Bounded timeout for `AcpProcess::close` (`crates/core/src/acp/client.rs`)
- Add `const ACP_READER_JOIN_TIMEOUT: Duration = Duration::from_secs(2);` and `const ACP_READER_JOIN_POLL_INTERVAL: Duration = Duration::from_millis(10);`.
- Implement `join_handle_if_not_current_with_timeout(slot, timeout)` using `JoinHandle::is_finished()` polling until `deadline`.
- If finished before `deadline`, call `join()`.
- If still running after `deadline`, log a warning and detach the handle (`drop(h)`) so shutdown never hangs indefinitely.
- Keep `join_handle_if_not_current` delegating to `join_handle_if_not_current_with_timeout(slot, ACP_READER_JOIN_TIMEOUT)`.

## Non-Goals (separate follow-up)
- Reducing GPUI background CPU usage (`AnimationElement` / `prepaint` when unfocused) will be addressed separately after profiling which animations run continuously.

## Verification Plan (TDD)
1. Unit tests in `crates/core/src/hub_reader.rs`:
   - Repeated `load_hub_session_agent_meta` calls reuse cached entries without re-opening the file (tracked via an internal test counter).
   - Modifying `hub.db` invalidates the cache and returns updated metadata.
   - `load_hub_peer_owners` reuses the cached snapshot and reflects updates.
   - Corrupt JSON in one `session_agent_meta` row still returns `CoreError::Parse` for that row while leaving valid rows readable.
2. Unit tests in `crates/core/src/acp/client.rs`:
   - `join_handle_if_not_current_with_timeout` returns promptly and joins a thread that finishes before timeout.
   - `join_handle_if_not_current_with_timeout` returns within a bounded window instead of blocking forever when a thread stays blocked past timeout.
3. Full workspace checks: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`.
