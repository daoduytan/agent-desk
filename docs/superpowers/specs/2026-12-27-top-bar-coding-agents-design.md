# Design: Top Bar Coding Agents Quota Strip

- **Date:** 2026-12-27
- **Scope:** Small UI/layout change in `crates/app`
- **Status:** Draft — awaiting approval

## Intent & Why

Users want to glance at the quota status of their most-used coding agents directly from the top bar without opening `Settings → Coding Agents`, inspect richer quota/usage details on hover, and jump straight to the Coding Agents settings page via a `More` button to see all agents or manage/enable others.

## Goals

- Show up to **4** (or **3** when space is tight — default cap **4**) enabled coding agents in a compact strip on the **right** side of the top bar, immediately to the left of `Settings`, plus a `More` (`…`) button.
- Auto-rank displayed agents from existing app state:
  1. Exclude disabled agents (`coding_agent_settings.disabled_agents`).
  2. Always prioritize `coding_agent_settings.default_agent` first (when enabled).
  3. Rank remaining enabled agents by session count in `state.snapshot.sessions` (descending).
  4. Break ties using `INTEGRATED_CODING_AGENTS` canonical order.
- Communicate **quota status** visually on each chip **without requiring percentage numbers**:
  - `QuotaKind::Quota`: mini status dot/bar colored by `quota_severity(min_remaining)` (`Good` → `status_positive`, `Warning` → `accent_amber`, `Critical` → `status_negative`).
  - `QuotaKind::UsageStats`: neutral/positive-info dot indicating active usage stats exist.
  - `QuotaKind::Unavailable`, unsupported (`!agent_supports_quota`), or not yet loaded: muted/subtle dot (`text_muted`).
- Render a rich **hover tooltip card** via GPUI `.tooltip(...)` containing:
  - Agent name, session count in app, and current status summary.
  - For `QuotaKind::Quota`: quota groups and buckets with progress bars, remaining percentage, and relative reset time (`format_bucket_label`, `format_quota_percent`, `format_reset_time_relative`).
  - For `QuotaKind::UsageStats`: 30-day usage summary (`sessions`, `prompts`, `tokens` via `format_compact_tokens`, `cost_usd`).
  - For `QuotaKind::Unavailable` / unsupported / loading: concise status message (error text, "Quota not supported yet", or "Refreshing…").
- Clicking any agent chip **or** the `More` button opens `Settings → Coding Agents` (`open_settings_modal(SettingsTab::CodingAgents, window, cx)`).

## Non-Goals

- Adding manual pinning/reordering UI or new persisted settings.
- Adding a quick dropdown/popover overlay for `More` (opening `Settings → Coding Agents` directly avoids duplicating state and UI).
- Changing `crates/core/src/coding_agent_quota.rs` probe logic, `crates/server`, or `web/`.
- Changing `WINDOW_MIN_WIDTH` (`880px`) or `TITLEBAR_BAND_HEIGHT` (`38px`).

## Anti-Goals

- Crowding the top bar at `880px` so window dragging breaks or tabs truncate.
- Forcing percentages onto usage-stats agents (`OpenCode`, `Cline`) or unsupported agents (`Cursor/Grok Build`, `Devin`).
- Leaving hardcoded agent lists disconnected from `INTEGRATED_CODING_AGENTS`.

## Constraints

- Preserve Rust/GPUI separation: pure ranking and quota-badge summary helpers live in `crates/app/src/top_bar.rs` with unit tests that run without GPU.
- Reuse existing `agent_logo`, `ui_kit`, theme tokens (`bg_card`, `bg_raised`, `bg_hover`, `border_hairline`, `status_positive`, `accent_amber`, `status_negative`, `text_primary`, `text_secondary`, `text_muted`), and `agent_desk_core::coding_agent_quota` helpers.
- Keep `WindowControlArea::Drag` spacers balanced on both sides of the centered 5-tab navigation bar.

## Layout

```text
[● ● ●]   (drag)   [ Conversation | Features | Workflows | PR / MR | Extensions ]   (drag)   [AGY• OC• CDX• CLN• | …] [⚙]
```

## Approaches

- **Approach A (Chosen): Compact right-side agent strip next to `Settings` + rich hover tooltip + `More` opens `Settings → Coding Agents`.**
  - Keeps top bar clean, groups status indicators on the right, reuses GPUI `.tooltip(...)` and the existing `Settings → Coding Agents` modal with zero new overlay state.
  - Tradeoff: seeing agents #5–#6 requires opening the Settings modal.
- **Approach B (Rejected): Same right-side strip, but `More` opens a quick popover listing all 6 agents before linking to Settings.**
  - Lets users glance at all 6 agents without opening Settings, but duplicates `Settings → Coding Agents` and adds overlay/dismiss/Esc state.
- **Approach C (Rejected): Place the agent strip on the left next to macOS traffic lights.**
  - Leaves the right side minimal with only `Settings`, but crowds window controls and separates status indicators from `Settings`.

## Decided by User

- Auto-rank top 3–4 agents by app session count, prioritizing `default_agent`.
- Focus on communicating quota **status** (percentage was only an example).
- Use Approach A (right-side strip + hover card + `More` opens `Settings → Coding Agents`).

## Left to the Builder

- Exact cap between 3 and 4 chips (default to 4 if it fits cleanly at `880px`, or 3 if tighter; keep it a named constant).
- Exact chip styling: icon + tiny dot vs icon + compact progress bar, padding, and border styling within the 38px top bar.
- Exact tooltip card width, typography, and max buckets shown on hover.
- Checking whether `CodingAgents` settings tab needs any scroll/highlight when clicked from a specific agent chip (optional; opening `SettingsTab::CodingAgents` directly is sufficient).
