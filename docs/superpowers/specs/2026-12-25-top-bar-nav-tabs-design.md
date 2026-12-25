# Design: Top Bar Centered Navigation Tabs

- **Date:** 2026-12-25
- **Scope:** Small UI/layout change in `crates/app`
- **Status:** Draft — awaiting approval

## Intent & Why

The 38px top bar currently has a large empty center drag region while `Workflows`, `PR / MR`, and `Extensions` sit hidden inside the `…` (`More tools`) dropdown, and `Features` sits alone on the right. Switching back to Chat relies on toggling off the active tool. Promoting all views into a centered segmented tab bar makes primary navigation visible at a glance, removes an extra click, and balances the header like the reference layout (1DevTool).

## Goals

- Replace the right-aligned `Features` pill and `…` dropdown with a centered segmented pill bar containing 5 explicit tabs:
  1. **Chat**
  2. **Features** (status dot + active count badge)
  3. **Workflows** (status dot + active runs count badge)
  4. **PR / MR** (open count badge, hidden when `0`, capped at `99+`)
  5. **Extensions**
- Clicking a tab navigates directly to that view (no toggle-back-to-chat ambiguity).
- Treat `ChatViewMode::Chat`, `ChatViewMode::Diff`, and `ChatViewMode::Subagent { .. }` as highlighting the **Chat** tab so one tab is always active.
- Temporarily remove the `Context usage` pill from the top bar while keeping `agent_desk_core::context_usage` intact for future reuse.
- Remove the now-redundant `…` trigger, `render_tools_dropdown_overlay`, and `tools_dropdown_open` state/plumbing.
- Keep balanced `WindowControlArea::Drag` spacers on both sides of the centered tab bar.

## Non-Goals

- Adding `Remote`, `Activity`, or `Search ⌘K` controls to the top bar in this change.
- Deleting or modifying `agent_desk_core::context_usage` calculation logic.
- Changing `WINDOW_MIN_WIDTH` (`880px`) or `TITLEBAR_BAND_HEIGHT` (`38px`).
- Redesigning the internal layout of Chat, Features, Workflows, PR / MR, or Extensions views.

## Anti-Goals

- Crowding the top bar at `880px` so window dragging becomes difficult.
- Leaving dead `tools_dropdown_open` state or an empty `…` dropdown behind.

## Constraints

- Preserve Rust/GPUI separation: pure tab model & active-state/badge computation tested in `crates/app/src/top_bar.rs` without GPU.
- Preserve existing shortcut tooltips on the tabs (using `ShortcutActionId::OpenFeatures`, `OpenWorkflows`, `OpenPullRequests`, `OpenExtensions`) and keep `Settings` button with its existing status dot (`settings_indicator`).
- Follow existing theme tokens (`bg_deep`, `bg_card`, `bg_raised`, `bg_hover`, `border_hairline`, `border_strong`, `accent_primary`, `accent_amber`, `status_positive`, `text_primary`, `text_secondary`, `text_muted`).

## Layout

```text
[● ● ●] [Sidebar]   (drag)   [ Chat | Features •2 | Workflows •1 | PR/MR 3 | Extensions ]   (drag)   [⚙]
```

- **Left:** 84px traffic-light spacer + `Toggle Sidebar` icon button.
- **Left Drag Spacer:** `flex_1` with `WindowControlArea::Drag`.
- **Center Segmented Bar:** rounded container (`bg_card` + `border_hairline`) holding 5 compact pill buttons (`Chat`, `Features`, `Workflows`, `PR / MR`, `Extensions`).
- **Right Drag Spacer:** `flex_1` with `WindowControlArea::Drag`.
- **Right:** `Settings` icon button with its existing status indicator dot.

## Approaches Considered

- **Approach A (Chosen): Centered segmented pill bar (`Chat | Features | Workflows | PR / MR | Extensions`) + `Settings` on the right.**
  - Matches the reference layout, fills the empty center cleanly, and separates frame controls (left), primary navigation (center), and settings (right).
  - Tradeoff: splits the drag region into two `flex_1` spacers (~100px each at 880px minimum width), which is still comfortable for dragging on macOS.
- **Approach B (Rejected): Right-aligned inline pill group next to `Settings`.**
  - Keeps one continuous drag region in the center, but leaves the middle empty and crowds navigation tabs alongside utility controls on the right.

## Left to the Builder

- Exact icon choice for **Chat** (reuse an existing `IconName` such as `MessageSquare`).
- Exact inner padding/spacing/font size for the segmented bar pills so all 5 tabs fit comfortably at `880px`.
- Checking existing unit tests in `crates/app/src/top_bar.rs` and `crates/app/src/view.rs` that assert on `tools_dropdown_open` or `render_tools_dropdown_overlay` and updating/removing them cleanly.
- Deciding whether `Chat` tab should also carry a shortcut tooltip (no `OpenChat` shortcut exists today, so a plain `"Chat"` tooltip is fine).
