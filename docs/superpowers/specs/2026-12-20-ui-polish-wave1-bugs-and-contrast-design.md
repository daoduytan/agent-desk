# UI Polish Wave 1 — Critical UX Bugs & Light/Dark Contrast Parity

**Branch:** `fix/ui-polish-go-parity` (base `8c9db11`)
**Scope:** `crates/app/` only (plus this spec). Zero new crate dependencies. Zero edits to `../agent-manager`, `crates/core`, `crates/server`, or `web/`.

## 1. Goals

Fix the highest-impact UX bugs and Light/Dark contrast regressions identified during the Go vs Rust UI/UX audit, without reverting or duplicating changes already landed in `0a25d87` and `8c9db11` (agent logos, unified `AgentModelPicker`, anchored header popovers, TOC rail, selection `Send`, bottom `Diff` toggle, split sub-session, standalone window):

1. **Global shortcuts input focus drift & Extensions `Esc`:** Single shared `AgentDeskView::all_text_inputs()` helper (all 53 `ComposerView` entities including the 15 GitForge and Extensions inputs) used by both `is_any_text_input_focused` and IME composition checks; `Escape` dismisses Extensions `pending_delete`, Extensions modals, and `composer_draft_project_menu_open`.
2. **Multiline Composer `Up` / `Down` caret movement:** Require `single_line` for non-popup `Navigate` fallback in `resolve_composer_key_action` (preserving `spotlight_input` and `popup_capture` navigation), and implement UTF-8-safe `ComposerState::move_up()` / `move_down()` for multiline prompts.
3. **Composer `+` double-toggle, agent-aware placeholder & interactive draft project pill:** Stop `mouse_down` propagation on `composer-plus-menu-btn`; format active-session placeholder using `active_composer_agent_type().display_name()`; add `selectable_draft_projects()` / `set_draft_project()` and an upward project selector popover on `composer-draft-project-pill` for plain new-session drafts.
4. **Sidebar mode exit, active highlight & theme-aware colors:** Clicking Project/Group/Lifecycle/Label/Status-Clear closes inbox overlays and resets `Workflows` / `PullRequests` / `Extensions` back to `Chat`; guard active highlights against non-Chat modes and against highlighting both parent Project and child Group; replace static `label_color_rgb` with `theme::label_color_tokens(..., mode).dot`.
5. **Chat `Branch` guard, Thinking/Tool header-only toggle, bottom bar icon & selection scroll dismiss:** Restrict `Branch` chip to assistant messages; move Thinking and Tool expand/collapse click handlers to their summary header rows only; distinguish Git branch icon from plain workspace folder icon in the bottom bar; dismiss `ChatSelectionPopover` on scroll wheel and clear `TextLayoutRegistry` when switching sessions.
6. **Inbox Light-mode active card contrast & bounded `Needs approval`:** Return `p.bg_card` for selected `Idle`/`Running` cards in Light mode (`session_card_palette`); put `Needs approval` items inside a `max_h(220px)` scroll container.
7. **Collapsed Sidebar `MIN_CHAT_WIDTH` guard:** Shrink `inbox_w` toward `INBOX_MIN_WIDTH` in `ShellLayout::effective_widths_collapsed` when remaining chat width drops below `MIN_CHAT_WIDTH`.
8. **Extensions inline delete confirm, Skill Hint Undo & tokenization:** Two-step inline delete confirmation (`PendingExtensionDelete`) on Subagent, Skill, and MCP cards; fix `ext-skill-hint-undo` to restore `selected_agent_by_session` for active sessions using `active_composer_agent_type()`; tokenize `render_sync_target_toggles`, `render_model_binding_mode_row`, and `render_probe_result_panel` onto `ThemeTokens`.
9. **Root text color, translucent-tint contrast, no-op hovers & PR Diff tokens:** Change root `.text_color(rgb(0xf4f4f5))` to `p.text_primary`; replace `p.btn_primary_ink` on faint tints/inactive pills with `p.text_primary` / `p.text_secondary` / status inks in `view.rs` and `gitforge_view.rs`; fix Queue `"Gửi ngay"` and no-op `.hover(...)` styles; render PR diffs with `ThemeTokens` diff colors and `Menlo` font.

## 2. Non-Goals

Deferred to Waves 2–5: full English translation across secondary screens, hiding Column 2 Inbox on Workflows/PRs/Extensions, moving Extensions modals to root overlay, `ToolGroup` collapsing, `ScrollToBottomButton`, `ReplySuggestionBar`, `MarkdownPanel`, `Tasks`, `Errors`, `CodingAgentsPanel`, and `web/` PWA parity.

## 3. Verification Gates

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- `cargo build --bin agent-desk`
