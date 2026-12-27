# Top Bar Coding Agents Quota Strip Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Display up to 4 auto-ranked coding agents with visual quota status indicators, rich hover tooltip cards, and a `More` button opening `Settings → Coding Agents` on the right side of the 38px top bar.

**Architecture:** Add pure ranking and quota status/hover-summary helpers in `crates/app/src/top_bar.rs` (unit-tested without GPU), reusing existing `agent_desk_core::coding_agents::INTEGRATED_CODING_AGENTS` and `agent_desk_core::coding_agent_quota` helpers. Render a compact pill strip immediately to the left of the `Settings` icon button using `agent_logo`, status dots colored by quota status, and a custom GPUI `.tooltip(...)` card on hover; clicking any chip or the `More` button calls `open_settings_modal(SettingsTab::CodingAgents, window, cx)`.

**Tech Stack:** Rust (Edition 2024), GPUI, `agent-desk-core`

**Spec:** [2026-12-27-top-bar-coding-agents-design.md](../specs/2026-12-27-top-bar-coding-agents-design.md)

## Global Constraints

- Do not modify `crates/core`, `crates/server`, or `web/`.
- Do not change `WINDOW_MIN_WIDTH` (`880.0`) or `TITLEBAR_BAND_HEIGHT` (`38.0`).
- Keep pure ranking/status computation in `crates/app/src/top_bar.rs` decoupled from GPUI `Render` and covered by unit tests without GPU.
- Do not add manual pinning UI, new persisted settings, or a `More` popover overlay.
- Do not force percentage text onto the top bar chips; convey status visually via dot/bar tone and show details in the hover card.
- Reuse existing theme tokens (`bg_card`, `bg_raised`, `bg_hover`, `border_hairline`, `status_positive`, `accent_amber`, `status_negative`, `text_primary`, `text_secondary`, `text_muted`) and `WindowControlArea::Drag` spacers on both sides of the centered 5-tab bar.
- Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo build --bin agent-desk` with 0 errors and 0 warnings before finishing.

## Review Focus

- **All agents disabled or `default_agent` disabled:** If `default_agent` is somehow disabled in an inconsistent struct, it must not appear in the strip; if fewer than `TOP_BAR_AGENT_LIMIT` agents are enabled, return only the enabled ones without panicking.
- **Sessions with non-integrated / unknown agent types:** Counting session usage must ignore agents outside `INTEGRATED_CODING_AGENTS` so ranking stays bounded and clean.
- **Quota bucket fraction edge values (`NaN`, `< 0.0`, `> 1.0`) or empty `groups`:** `QuotaKind::Quota` with empty `groups` must fall back to `TopBarQuotaBadge::Unavailable` rather than panicking or pretending to be `Good`.
- **Usage-stats agents (`OpenCode`, `Cline`) with `0` usage:** Still render as `UsageStats` (neutral info tone) and format `0` tokens/cost cleanly without `NaN`.
- **Hover card when quota probe is currently refreshing:** Show `"Refreshing quota…"` (or keep stale data + refreshing note) instead of showing a misleading error.

---

### Task 1: Pure Ranking & Quota Summary Model

**Files:**
- Modify: `crates/app/src/top_bar.rs`

**Interfaces:**
- Consumes:
  - `agent_desk_core::coding_agents::{CodingAgentSettings, INTEGRATED_CODING_AGENTS}`
  - `agent_desk_core::coding_agent_quota::{CodingAgentQuota, QuotaKind, QuotaSeverity, agent_supports_quota, quota_min_remaining_fraction, quota_severity}`
  - `agent_desk_core::models::AgentType`
  - `std::collections::BTreeMap`
- Produces:
  - `pub const TOP_BAR_AGENT_LIMIT: usize = 4;`
  - `pub enum TopBarQuotaBadge { Good, Warning, Critical, UsageStats, Refreshing, Unavailable, Unsupported }`
  - `pub struct TopBarAgentChip { pub agent: AgentType, pub session_count: usize, pub is_default: bool, pub badge: TopBarQuotaBadge, pub min_remaining: Option<f64> }`
  - `pub fn classify_top_bar_quota_badge(agent: &AgentType, quota: Option<&CodingAgentQuota>, is_refreshing: bool) -> (TopBarQuotaBadge, Option<f64>)`
  - `pub fn build_top_bar_agent_chips(settings: &CodingAgentSettings, session_agents: &[AgentType], quotas: &BTreeMap<String, CodingAgentQuota>, quotas_refreshing: bool, refreshing_agent: Option<&AgentType>, limit: usize) -> Vec<TopBarAgentChip>`

- [ ] **Step 1: Write failing unit tests in `crates/app/src/top_bar.rs` (`#[cfg(test)] mod tests`)**

Add tests verifying:
1. `agent_chips_prioritize_default_then_session_count_then_canonical_order` — with `default_agent = Codex`, sessions `[OpenCode, OpenCode, Cline, Antigravity, Antigravity, Antigravity]`, assert order is `[Codex, Antigravity, OpenCode, Cline]` with counts `[0, 3, 2, 1]` and `is_default` true only on `Codex`.
2. `agent_chips_exclude_disabled_agents_and_respect_limit` — disabled `OpenCode` and `default_agent = Codex` disabled (inconsistent input) are both excluded; `limit = 3` caps output to 3; `limit = 0` returns empty.
3. `classify_quota_badge_covers_all_states`:
   - `QuotaKind::Quota` with bucket `0.8` → `(Good, Some(0.8))`
   - `QuotaKind::Quota` with bucket `0.3` → `(Warning, Some(0.3))`
   - `QuotaKind::Quota` with bucket `0.05` → `(Critical, Some(0.05))`
   - `QuotaKind::Quota` with empty `groups` → `(Unavailable, None)`
   - `QuotaKind::UsageStats` → `(UsageStats, None)`
   - `QuotaKind::Unavailable` or `None` on supported agent → `(Unavailable, None)`
   - `is_refreshing = true` on supported agent with no quota → `(Refreshing, None)`
   - Unsupported agent (`AgentType::Cursor`, `AgentType::Devin`) → `(Unsupported, None)` even if `is_refreshing = true`.
4. `agent_chips_ignore_non_integrated_or_duplicate_ties` — ties break by `INTEGRATED_CODING_AGENTS` order; unknown agent types do not displace integrated agents.
5. `agent_chips_refreshing_preserves_existing_badge_when_quota_present` — when `is_refreshing = true` and a valid `QuotaKind::Quota` already exists, badge stays `Good`/`Warning`/`Critical` rather than flickering to `Refreshing`.

- [ ] **Step 2: Run tests to confirm RED**

Run: `cargo test -p agent-desk-app top_bar::tests`
Expected: FAIL because `TopBarQuotaBadge`, `TopBarAgentChip`, `classify_top_bar_quota_badge`, and `build_top_bar_agent_chips` do not exist.

- [ ] **Step 3: Implement `TOP_BAR_AGENT_LIMIT`, `TopBarQuotaBadge`, `TopBarAgentChip`, `classify_top_bar_quota_badge`, and `build_top_bar_agent_chips` in `crates/app/src/top_bar.rs`**

Implementation notes:
- `classify_top_bar_quota_badge`: check `!agent_supports_quota(agent)` first → `(Unsupported, None)`. If `quota` is `Some(q)`:
  - `QuotaKind::Quota` → call `quota_min_remaining_fraction(q)`. If `Some(frac)`, map `quota_severity(frac)` to `Good`/`Warning`/`Critical`; else `(Unavailable, None)`.
  - `QuotaKind::UsageStats` → `(UsageStats, None)`.
  - `QuotaKind::Unavailable` → if `is_refreshing` then `(Refreshing, None)` else `(Unavailable, None)`.
- If `quota` is `None` → if `is_refreshing` then `(Refreshing, None)` else `(Unavailable, None)`.
- `build_top_bar_agent_chips`: count `session_agents` per `AgentType::as_str()` only for agents in `INTEGRATED_CODING_AGENTS`; filter out disabled agents via `settings.disabled_agents.contains(agent)`; sort by `(!is_default, Reverse(count), canonical_idx)`; truncate to `limit`.

- [ ] **Step 4: Run tests to confirm GREEN**

Run: `cargo test -p agent-desk-app top_bar::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/top_bar.rs
git commit -m "feat(app): add top bar coding agent ranking and quota badge model"
```

---

### Task 2: Top Bar Coding Agent Strip, Hover Tooltip Card & Verification

**Files:**
- Modify: `crates/app/src/top_bar.rs`

**Interfaces:**
- Consumes:
  - `TOP_BAR_AGENT_LIMIT`, `TopBarAgentChip`, `TopBarQuotaBadge`, `build_top_bar_agent_chips` from Task 1
  - `crate::icons::{agent_logo, icon, IconName::MoreHorizontal}`
  - `crate::remote_access_state::SettingsTab::CodingAgents`
  - `agent_desk_core::coding_agent_quota::{clamp_fraction, current_time_ms, format_bucket_label, format_compact_tokens, format_quota_percent, format_reset_time_relative, quota_severity, CodingAgentQuota, QuotaKind, QuotaSeverity}`
  - `self.state.coding_agent_settings`, `self.state.snapshot.sessions`, `self.state.coding_agent_quotas`, `self.state.quotas_refreshing`, `self.state.refreshing_quota_agent`
- Produces:
  - `fn quota_badge_color(badge: TopBarQuotaBadge, p: &ThemeTokens) -> Rgba`
  - `impl AgentDeskView`: `render_top_bar_agent_strip(&self, p: &ThemeTokens, cx: &mut Context<Self>) -> Div`
  - Private helper `render_agent_quota_tooltip(...) -> AnyView` (or GPUI `.tooltip(...)` builder) rendering the rich hover card.

- [ ] **Step 1: Add `quota_badge_color` and `render_top_bar_agent_strip` in `crates/app/src/top_bar.rs`**

Layout & interaction details (matching spec):
- Container `div().id("top-bar-coding-agents")`: compact pill (`p(px(2.0))`, `rounded(px(8.0))`, `bg(p.bg_card)`, `border_1()`, `border_color(p.border_hairline)`, `flex().items_center().gap(px(2.0))`, `flex_shrink_0()`).
- Each agent chip (`h(px(22.0))`, `px(5.0)`, `rounded(px(6.0))`, `cursor_pointer()`, hover `bg(p.bg_hover)`):
  - `agent_logo(&chip.agent, p.text_secondary, px(13.0))`
  - Tiny status dot (`ui_kit::status_dot(color, px(5.5))`) colored by `quota_badge_color(chip.badge, p)`:
    - `Good` → `p.status_positive`
    - `Warning` → `p.accent_amber`
    - `Critical` → `p.status_negative`
    - `UsageStats` → `p.accent_primary`
    - `Refreshing` | `Unavailable` | `Unsupported` → `p.text_muted`
  - Clicking calls `this.open_settings_modal(SettingsTab::CodingAgents, window, cx)`.
  - `.tooltip(...)` renders a compact card (`w(px(230.0))`, `bg(p.bg_card)`, `border_1()`, `border_color(p.border_strong)`, `rounded(px(8.0))`, `p(px(10.0))`, `flex().flex_col().gap(px(6.0))`):
    - Header: agent logo + `chip.agent.display_name()` + session count badge (e.g., `"3 sessions"` / `"Default"`).
    - `QuotaKind::Quota` with non-empty `groups`: for each group, group name + each bucket row with `format_bucket_label`, `format_quota_percent`, mini progress bar (`clamp_fraction`), and relative reset time (`format_reset_time_relative`). If refreshing, add subtle `"Refreshing…"` footer.
    - `QuotaKind::UsageStats`: 30-day grid/rows with `sessions`, `prompts`, `tokens` (`format_compact_tokens` sum of input+output+reasoning), and `$cost` (`format!("${:.2}", stats.cost_usd)`).
    - `Refreshing` (no cached data): `"Refreshing quota…"`.
    - `Unsupported`: `"Quota not supported yet."`.
    - `Unavailable`: `quota.error` if present, else `"Quota unavailable."`.
- Trailing `More` button (`id("top-bar-coding-agents-more")`, `IconName::MoreHorizontal`, `w(px(22.0))`, `h(px(22.0))`, tooltip `"Coding Agents & Quota"`): clicking calls `this.open_settings_modal(SettingsTab::CodingAgents, window, cx)`.
- Wire `render_top_bar_agent_strip(p, cx)` into `render_top_bar` immediately before `settings_btn` on the right side. Keep both `flex_1` `WindowControlArea::Drag` spacers around `nav_bar`.

- [ ] **Step 2: Run full verification gate**

Run:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --bin agent-desk
```
Expected: all 4 commands exit 0 with 0 errors and 0 warnings.

- [ ] **Step 3: Commit**

```bash
git add crates/app/src/top_bar.rs
git commit -m "feat(app): show coding agent quota strip and hover card in top bar"
```
