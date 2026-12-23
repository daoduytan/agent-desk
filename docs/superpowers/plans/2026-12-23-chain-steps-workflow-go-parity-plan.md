# Chain Steps / Workflow Attach Flow — Implementation Plan

**Spec:** [2026-12-23-chain-steps-workflow-go-parity-design.md](../specs/2026-12-23-chain-steps-workflow-go-parity-design.md)

---

## Step 1 — Pure Rust State & Helpers (TDD)

**Files:** `crates/app/src/workflow_state.rs`, `crates/app/src/menu_nav.rs`

1. Add `WorkflowStarterPreset` and `workflow_starter_presets()` (2 Go starter presets: `code-review-push`, `plan-implement-test`).
2. Add `filter_workflow_templates_for_project(templates, project_name, workspace_path)` and `filter_workflow_templates_by_query(templates, query)` + `format_workflow_step_summary(steps)`.
3. Add `WorkflowAttachDraft::from_starter_preset(&WorkflowStarterPreset)` (sets `source = Template`, `template_id = None`, `template_name = Some(preset.name)`, auto `combine_mode`).
4. Add `add_step_with_mode(kind, session_mode)` on step draft containers (`WorkflowTemplateEditorDraft`, `WorkflowRunLauncherDraft`, `WorkflowAttachDraft`, `WorkflowRunStepsEditorDraft`, and automation follow-up editor) while preserving existing `add_step(kind)` convenience wrappers.
5. Add accordion expansion state (`expanded_step_index: Option<usize>`) on `WorkflowUiState` (default `Some(0)` when opening an editor, updated to `Some(new_idx)` on add/select, toggled to `None` when clicking an already-expanded step) and helper predicates:
   - `WorkflowAttachDraft::should_show_combine_toggle(&self, prompt: &str) -> bool`
   - `WorkflowAttachDraft::numbered_preview_line(&self, prompt: &str, has_composer_attachments: bool) -> String`
   - `attach_popover_search_query: String` (cleared on close/pick)
6. Extend `WorkflowAttachPopoverAction` with `Preset(&'static str)` (or `String`) and remove `OpenWorkflows` when starter presets are shown.
7. Write unit tests first covering all helpers, presets, filtering, search, combine toggle visibility, and accordion expand/collapse.

## Step 2 — Desktop GPUI Views & Interactions

**Files:** `crates/app/src/view.rs`, `crates/app/src/workflow_view.rs`, `crates/app/src/menu_nav_view.rs`, `crates/app/src/state.rs`

1. **Entry point (`+` menu -> `Chain steps / Workflow`)**:
   - In `handle_toggle_workflow_attach_popover`: if `self.state.workflows.attach.is_some()`, call `open_workflow_attach_modal(window, cx)` directly instead of opening the picker popover.
   - When `attach.is_none()`, open the picker modal (`attach_popover_open = true`), clear `wf_attach_search_input`, and focus the search input (when `>= 5` filtered templates) or root focus handle.
2. **Centered Picker Modal (`render_composer_attach_modal`)**:
   - Render as a centered backdrop modal overlay (just like `render_active_modal` backdrop, clicking backdrop or `Esc` closes it) instead of a cramped bottom-36px popover.
   - Header: workflow icon + `"Chain next steps"` + subtitle + close `✕`.
   - Action cards: `Custom follow-up steps`, and `Hand off to existing session` **only when a selectable target session exists**.
   - Section bar: `Saved templates (N)` or `Starter presets`, with `wf_attach_search_input` when `filtered_saved.len() >= 5`.
   - List: project-filtered saved templates (with project badge + `N steps · summary`), or empty search hint, or starter presets.
   - Clicking any saved template or preset attaches immediately, closes picker, clears search, and focuses `self.composer`.
3. **Accordion Step Editor (`render_workflow_step_editor_section`)**:
   - Render each step as an accordion card with step number badge, kind/mode pill, title + collapsed preview text, chevron (`▾`/`▸`), and `↑` / `↓` / `✕` buttons.
   - Render inline editor body inside the expanded card (`expanded_step_index == Some(idx)`).
   - Render vertical `↓` connectors between steps (and after locked steps).
   - Move add-step bar to the **bottom** with `+ Continue session`, `+ Open new session`, `+ Checkpoint` (and `+ Update Task` when `show_task_status_option` is true).
4. **Attach Editor Modal (`render_workflow_attach_modal`)**:
   - Header: icon + draft title + preview step count badge + `✕`.
   - Body: conditional combine mode toggle (`Append after request` / `Fill into template` when `should_show_combine_toggle(prompt)`), error banner, accordion step editor.
   - Footer: left `Save template` button (flushes inputs first, then opens template modal with sanitized steps); right `Cancel`, `Done` (`save_workflow_attach_editor`), and conditional `Run now` / `Queue now` when composer prompt is empty (commits editor, closes modal, calls `submit_attach_run(String::new(), window, cx)`).
5. **Composer Attach Chip (`render_composer_attach_chip`)**:
   - Header: badge + title + numbered preview step count + actions (`Run now`/`Queue now` when prompt empty, `Edit steps`, `×`).
   - Numbered preview line (`1. ... → 2. ...`).
   - Conditional combine mode pills only when `should_show_combine_toggle(prompt)`.

## Step 3 — Web PWA Helpers & Tests (TDD)

**Files:** `web/src/lib/workflows.ts`, `web/tests/workflows.test.ts`

1. Add `WorkflowStarterPreset`, `WORKFLOW_STARTER_PRESETS`, `filterWorkflowTemplatesForProject`, `filterWorkflowTemplatesByQuery`, `formatWorkflowStepSummary`.
2. Update `createAttachedDraftFromTemplate` to accept `WorkflowTemplate | WorkflowStarterPreset`.
3. Update `makeDefaultStepSpec(kind, sessionMode?)` to support `sessionMode` (`continue` vs `new`).
4. Add `shouldShowAttachCombineToggle(draft, prompt)` and `formatNumberedWorkflowPreviewLine(steps)`.
5. Add unit tests in `web/tests/workflows.test.ts` and verify with `node --test`.

## Step 4 — Web PWA Components & CSS

**Files:** `web/src/components/WorkflowAttachBar.tsx`, `web/src/components/WorkflowTemplateSheet.tsx`, `web/src/components/SessionDetail.tsx`, `web/src/styles.css`

1. `WorkflowAttachBar.tsx`:
   - Centered modal backdrop for `Chain next steps` picker with header/subtitle, action cards (hide Hand off when unavailable), project-filtered templates (`filterWorkflowTemplatesForProject`), search input when `>= 5` templates, and `WORKFLOW_STARTER_PRESETS` fallback.
   - Triggering menu when `draft !== null` opens the step editor directly.
   - Attach chip: `Run now / Queue now` button when prompt empty (`onQuickQueueNow`), numbered preview line, conditional combine mode toggle only when `draft.source === "template"` and prompt non-empty.
   - Editor modal: header with step count, conditional combine mode toggle inside body, accordion `WorkflowStepEditor`, footer with `Save template`, `Cancel`, `Done`, and conditional `Run now / Queue now`.
2. `WorkflowTemplateSheet.tsx` (`WorkflowStepEditor`):
   - Accordion flow cards with number badge, kind pill, title/preview, chevron, `↑`/`↓`/`✕`, inline expanded body, and `↓` connectors between steps.
   - Bottom add-step bar with `+ Continue session`, `+ Open new session`, `+ Checkpoint` (and optional `+ Update Task` when `showTaskStatusOption` is true).
3. `SessionDetail.tsx`:
   - Wire `sessionStatus`, `onQuickQueueNow={() => void handleSend("")}`, and open-editor-on-trigger when `attachDraft !== null`.
4. `styles.css`:
   - Style centered picker modal, search input, starter preset items, accordion step cards, `↓` flow connectors, bottom add-step bar, and editor footer (with mobile responsive rules).

## Step 5 — Verification

1. `cargo fmt --all -- --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo test --workspace`
4. `cargo build --bin agent-desk`
5. `cd web && npm run typecheck && node --test tests/workflows.test.ts && npm run build`
