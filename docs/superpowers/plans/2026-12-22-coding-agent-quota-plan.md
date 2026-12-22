# Coding Agent Quota Statistics — Implementation Plan

## Steps

1. **Core (`crates/core/src/coding_agent_quota.rs`):**
   - Write unit tests (RED) for all 4 parsers (`agy usage --json`, `opencode stats --json`, `codex account/rateLimits/read`, `cline history --json` with both `metadata.usage` and top-level `usage`), ANSI stripping, leading-JSON decoding, clamping, and formatting helpers.
   - Implement types, parsers, helpers, and bounded-timeout CLI/stdio probes (GREEN).
   - Export `pub mod coding_agent_quota;` from `crates/core/src/lib.rs`.
   - Run `cargo test -p agent-desk-core coding_agent_quota`.

2. **Server (`crates/server`):**
   - Add `coding_agent_quotas: BTreeMap<String, CodingAgentQuota>` to `ServerLiveState`, `WsServerMessage::Hello`, `WsServerMessage::CodingAgentQuotasUpdated`, `GET /api/state`, `GET /api/settings/coding-agents`.
   - Add `POST /api/settings/coding-agents/quota/refresh` route (optional `agentType` filter).
   - Add `ServerHandle::update_coding_agent_quotas(...)` and non-blocking startup quota probe.
   - Add/run unit tests in `crates/server`.

3. **Desktop GPUI (`crates/app`):**
   - Add `coding_agent_quotas`, `refreshing_quota_agents`, `refreshing_all_quotas` to `AgentDeskState` + pure helper tests.
   - Wire `handle_refresh_coding_agent_quotas` (single agent or all) and startup background refresh in `view.rs`.
   - Render quota bars, usage summaries, unavailable fallback, and refresh buttons in `remote_access_view.rs` (`append_coding_agents_tab`). Update the bottom notice banner.

4. **Mobile PWA (`web/`):**
   - Update `web/src/types.ts` and `web/src/api.ts`.
   - Add `web/src/lib/quota.ts` with pure formatting helpers.
   - Update `web/src/components/CodingAgentsSettingsSection.tsx` and wire state/WS in `web/src/App.tsx`.
   - Run `npm run typecheck`, `npm test`, `npm run build` in `web/`.

5. **Verification Gates:**
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
   - `cargo build --bin agent-desk`
