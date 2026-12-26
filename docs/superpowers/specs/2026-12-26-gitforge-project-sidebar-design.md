# Design: PR / MR 3-Column Layout with Project/Repo Sidebar

Date: 2026-12-26
Status: Proposed (awaiting approval)
Size: Small change

## Intent & Why
On the **GitHub & GitLab PR / MR** screen, the horizontal repo chip strip gets crowded with many repositories, and hiding Column 1 left the screen without a quick project/repo navigator. Restoring a dedicated 3-column layout (**Column 1: Repos · Column 2: PR / MR list · Column 3: Detail**) makes navigation consistent with `Conversation` and gives the top bar more room.

## Goals
- Provide a clean 3-column layout inside `render_pull_requests_view`:
  - **Column 1 (Sidebar):** `All repos` (total open count) + watched repositories (short name, provider indicator dot/icon, `open_pr_count` badge).
  - **Column 2 (List):** Existing Session-Inbox-styled PR / MR list (with relative timestamps and left accent bar) plus the compact `Open | Merged | All` segmented control.
  - **Column 3 (Detail):** Existing PR / MR detail pane.
- **Remove** the horizontal repo chip strip from the PR / MR top filter bar so the header stays minimal and single-row.
- **Reuse the existing sidebar toggle button** in `bottom_bar.rs` and the **`⌘B`** (`ToggleSidebar`) shortcut to show/hide Column 1 on the PR / MR screen.
- Keep `Conversation`'s `sidebar_collapsed` state completely independent from PR / MR.

## Non-Goals
- Showing the PR / MR sidebar on `Features`, `Workflows`, or `Extensions` (those stay unchanged).
- Adding a separate DB schema migration for linking `WatchedRepo` to local `Project` rows.
- Adding a custom drag-resize handle for Column 1 in PR / MR (fixed width matching the app sidebar token/width is sufficient for now).

## Anti-Goals
- Do **not** hide a watched repo just because no local project shares its name—users still watch remote-only repos.
- Do **not** couple `sidebar_view.rs` to `gitforge` state or break `Conversation` sidebar toggle persistence.

## Constraints
- Follow `AGENTS.md`: pure state in `gitforge_state.rs` (unit-testable without GPU), rendering in `gitforge_view.rs`.
- English UI copy matching the rest of the redesigned PR / MR screen.
- Pass `cargo fmt --all -- --check`, `cargo clippy -p agent-desk-app --all-targets -- -D warnings`, `cargo test -p agent-desk-app`, and `cargo build --bin agent-desk`.

## Approaches Considered

1. **Approach A — Dedicated PR / MR sidebar inside `render_pull_requests_view` *(Chosen)***
   - Renders Column 1 directly inside `gitforge_view.rs` styled with the same sidebar tokens (`bg_deep`, `border_hairline`, `sidebar_row_bg`, count badges).
   - Stores `sidebar_collapsed: bool` (default `false`) on `GitForgeUiState`.
   - Routes `toggle_sidebar()` and `bottom_bar.rs`'s toggle button icon/tooltip to `state.gitforge.sidebar_collapsed` when `chat_view_mode == ChatViewMode::PullRequests`.
   - **Trade-offs:** Clean module boundary, zero coupling with `sidebar_view.rs`, independent collapse state; slightly more code in `gitforge_view.rs`, no drag-resize handle initially.

2. **Approach B — Reuse global `render_sidebar` with a PR / MR mode**
   - Unhides Column 1 on `PullRequests` and swaps its body in `sidebar_view.rs`.
   - **Trade-offs:** Automatically gets resize handle and slide animation, but couples `sidebar_view.rs` to `gitforge` and shares `sidebar_collapsed` with `Conversation`.

## Decisions
- **Chosen approach:** Approach A (per user).
- **Toggle behavior:** Reuses the existing `bottom_bar` sidebar toggle button and `⌘B` shortcut.
- **Watched repos without a matching local project:** Still shown in Column 1 (builder call: group or annotate visually if `full_name` short name matches a local project in `state.snapshot.projects`, keeping `All repos` at the top and all watched repos selectable).
- **Column 1 width:** `240px` (`bg_deep`, `border_r_1` hairline), matching the visual weight of the app's main sidebar.
- **Top bar cleanup:** Move the `Open | Merged | All` segmented control into Column 2's compact header (or keep only the single clean top bar with title, open count, `Refresh`, and `Accounts & Repos`).

## Left to the Builder
- Exact hover/active row helper reuse (`ui_kit::sidebar_row_bg` or matching tokens).
- Optional subtle grouping or local-match indicator for watched repos matching `state.snapshot.projects`.
- Unit tests in `gitforge_state.rs` for `sidebar_collapsed` toggle helper and repo matching/sorting if added.
