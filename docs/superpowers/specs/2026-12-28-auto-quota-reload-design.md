# Automatic Coding Agent Quota Reload — Design

## Goal

Automatically keep coding agent quota/usage snapshots fresh in `agent-desk-server` without requiring manual Refresh clicks, while keeping CLI subprocess overhead bounded and preventing overlapping probes.

## Approach

Replace the one-shot `agent-desk-startup-quota-refresh` thread in `crates/server/src/runtime.rs` with a hybrid background scheduler (`crates/server/src/quota_refresher.rs`):

1. **Startup probe:** Run one initial probe immediately after server startup (preserving current behavior).
2. **Periodic refresh:** Re-probe every **5 minutes** (`DEFAULT_QUOTA_POLL_INTERVAL`) so rolling quota windows (`5h`, `weekly`) update even while idle.
3. **Event-driven refresh with cooldown:** Whenever the ACP bridge processes `AcpEvent::TurnCompleted`, wake the coordinator (`request_refresh()`).
   - If at least **30 seconds** (`DEFAULT_QUOTA_EVENT_COOLDOWN`) have passed since the last probe, probe immediately.
   - Otherwise wait only the remaining cooldown time, coalescing bursts of completions into a single probe.
4. **No overlapping probes & clean shutdown:** Track `in_flight` and `shutdown` under a `Mutex` + `Condvar` inside `QuotaRefreshCoordinator`. Calling `ServerHandle::shutdown()` wakes the loop immediately so the thread exits without waiting for the 5-minute timer.
5. **Existing broadcast path:** Reuse `WsServerMessage::CodingAgentQuotasUpdated` and `ServerUiEvent::CodingAgentQuotasUpdated` so both GPUI Desktop and Web PWA update automatically with no UI changes required.

## Out of Scope

- Changing quota parsers or per-agent CLI commands in `crates/core`.
- Adding user-facing interval configuration UI.
- Blocking manual Refresh requests on `POST /api/settings/coding-agents/quota/refresh` or Desktop GPUI (though they share the same broadcast path).
