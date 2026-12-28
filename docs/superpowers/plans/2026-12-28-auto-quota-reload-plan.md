# Automatic Coding Agent Quota Reload — Implementation Plan

## Steps

1. Create `crates/server/src/quota_refresher.rs` with pure scheduling helper unit tests first (RED):
   - Initial probe runs immediately when `last_probe_started_at` is `None`.
   - Periodic interval waits up to 5 minutes after the last probe.
   - Pending event refresh runs immediately once cooldown (30s) has elapsed, or waits only the remaining cooldown.
   - Bursts of multiple `request_refresh()` calls coalesce into one probe.
   - `shutdown()` wakes the coordinator and exits cleanly.
   - `spawn_quota_refresh_loop` invokes the probe callback on startup and on `request_refresh()`, and stops on `shutdown()`.
2. Implement `QuotaRefreshCoordinator` and `spawn_quota_refresh_loop` (GREEN).
3. Export `mod quota_refresher;` from `crates/server/src/lib.rs`.
4. Wire into `crates/server/src/runtime.rs`:
   - Instantiate `Arc<QuotaRefreshCoordinator>` with defaults (5m interval, 30s cooldown).
   - Store on `ServerHandle` and call `quota_refresher.shutdown()` in `ServerHandle::shutdown()`.
   - Replace the one-shot startup quota thread with `spawn_quota_refresh_loop`.
   - Call `request_refresh()` after `handle_acp_bridge_event` when `AcpEvent::TurnCompleted` arrives.
5. Run verification gates:
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
   - `cargo build --bin agent-desk`
