# Chain Steps / Workflow Attach Flow — Go Parity Design

**Date:** 2026-12-23
**Status:** Approved for implementation
**Reference:** `../agent-manager/web/src/components/workflows/WorkflowAttachControl.tsx`, `WorkflowStepListEditor.tsx`, `../agent-manager/web/src/lib/workflows.ts`, `../agent-manager/web/src/components/chat/SessionChatPane.tsx`
**Scope:** Both Desktop GPUI (`crates/app`) and Web PWA (`web/`)

---

## 1. Problem & Goal

Align the Chain Steps / Workflow attach flow in both the Desktop GPUI app and the Web PWA with the Go reference (`../agent-manager`):

1. **Picker Modal (`Chain next steps`)**:
   - Centered modal backdrop instead of an inline composer popover.
   - Clicking `Chain steps / Workflow` (in GPUI `+` menu or Web `＋ Chain steps` trigger) opens the **Step Editor modal directly** when a workflow is already attached, and opens the **Chain next steps picker modal** when no workflow is attached.
   - Quick actions:
     - `Custom follow-up steps` — creates a 1-step `Continue` custom draft and opens the Step Editor modal directly.
     - `Hand off to existing session` — **only rendered when at least one selectable target session exists** (hidden when none available); creates an `Existing` session handoff draft and opens the Step Editor modal directly.
   - Template section:
     - Filter saved templates by the active project context (`filter_workflow_templates_for_project` / `filterWorkflowTemplatesForProject`): global templates (`default_project_name` empty) are always included; project-scoped templates are included only when they match the current project (case-insensitive) and sorted ahead of global templates.
     - Show a search input (`Search workflow templates...`) when the project-filtered template list has `>= 5` items, matching case-insensitively across template name, project name, and step summary.
     - When there are 0 saved templates for the current project context, render the 2 Go **Starter Presets** (`code-review-push`, `plan-implement-test`) instead of an empty state.
     - Selecting a saved template or starter preset immediately attaches it, closes the picker modal, clears the search query, and restores focus to the Composer.

2. **Step Editor (`WorkflowStepEditor` / `render_workflow_step_editor_section`)**:
   - **Accordion cards + vertical flow connectors (`↓`)**:
     - Each step renders as a flow card with a numbered badge (`1`, `2`, ...), kind/mode pill, title/preview summary, collapsed preview text, expand/collapse chevron (`▾` / `▸`), and reorder/delete controls (`↑`, `↓`, `✕`).
     - Clicking a card header toggles expansion (`expanded_step_index: Option<usize>`): expanding a step renders its editing fields inline inside that card; clicking the active card collapses it.
     - Consecutive cards (and locked → editable transition) are connected by a centered `↓` flow arrow.
   - **Bottom Add-Step Bar**:
     - Positioned at the bottom of the step list (below the last card).
     - Distinct buttons matching Go:
       - `+ Continue session` (`AgentPrompt`, `Continue`)
       - `+ Open new session` (`AgentPrompt`, `New`)
       - `+ Checkpoint` (`Checkpoint`)
       - `+ Update Task` (`UpdateTaskStatus`, shown only when `show_task_status_option` is true, e.g., when a task context exists or legacy templates expose it).

3. **Attach Editor Modal (`WorkflowAttachEditor` / Web editor sheet)**:
   - Header displays workflow icon, draft title (`templateName` or `"Chain next steps"`), preview step count (`preview_steps.len()`), and close `✕` button.
   - Body includes:
     - Combine mode toggle (`Append after request` / `Fill into template`) **only when `source == Template` and the composer prompt is non-empty**.
     - Validation/action error banner if present.
     - Accordion step editor with bottom add-step bar.
   - Footer includes:
     - Left: `Save template` button (flushes edits, opens template editor with sanitized steps — stripping uploads and converting `existing` to `continue`).
     - Right: `Cancel` / `Done` (validates & commits draft) + conditional **`Run now` / `Queue now`** primary button when the composer prompt is empty (`Queue now` when active session is busy/running/waiting_permission, `Run now` otherwise). Clicking it validates/commits edits, closes the modal, and immediately starts the attached workflow run.

4. **Composer Attach Chip (`render_composer_attach_chip` / Web `.wf-attach-chip`)**:
   - Header shows workflow badge, draft title (`templateName` or `"Next steps"`), and preview step count (`preview_steps.len()`).
   - Actions:
     - Conditional **`Run now` / `Queue now`** button when composer prompt is empty.
     - **`Edit steps`** button (opens Attach Editor modal).
     - **`×`** detach button.
   - Numbered preview line: `1. Step A → 2. Step B → ...`.
   - Combine mode toggle (`Append after request` / `Fill into template`) is **only shown when `source == Template` and composer prompt is non-empty**.

---

## 2. Architectural Boundaries

- No changes to `crates/core` or `crates/server` are needed: `WorkflowStepKind::UpdateTaskStatus`, `WorkflowStepSpec`, `WorkflowSessionMode`, and `start_run` already support all step kinds (including starter presets and empty-prompt runs).
- **Desktop GPUI (`crates/app`)**:
  - Keep pure state & logic in `crates/app/src/workflow_state.rs` (starter presets, `filter_workflow_templates_for_project`, `filter_templates_by_query`, `format_step_summary`, `WorkflowAttachDraft::from_starter_preset`, `add_step_with_mode`, accordion `expanded_step_index`, `should_show_combine_toggle`, `should_show_quick_queue`).
  - Keep modal & layout rendering in `crates/app/src/workflow_view.rs`, `crates/app/src/view.rs`, and keyboard navigation in `crates/app/src/menu_nav.rs` / `crates/app/src/menu_nav_view.rs`.
- **Web PWA (`web/`)**:
  - Keep pure helpers in `web/src/lib/workflows.ts` (`WORKFLOW_STARTER_PRESETS`, `filterWorkflowTemplatesForProject`, `filterWorkflowTemplatesByQuery`, `formatWorkflowStepSummary`, `createAttachedDraftFromTemplate` supporting starter presets, `makeDefaultStepSpec(kind, sessionMode)`).
  - Update `web/src/components/WorkflowAttachBar.tsx`, `web/src/components/WorkflowTemplateSheet.tsx`, `web/src/components/SessionDetail.tsx`, and `web/src/styles.css`.
  - Unit tests in `web/tests/workflows.test.ts` and Rust unit tests in `crates/app/src/workflow_state.rs`, `crates/app/src/workflow_view.rs`, and `crates/app/src/menu_nav.rs`.

---

## 3. Non-Goals

- Do not introduce Kanban/Task management screens (not in current milestone); `+ Update Task` remains gated by `show_task_status_option` just like Go.
- Do not modify `../agent-manager`.
