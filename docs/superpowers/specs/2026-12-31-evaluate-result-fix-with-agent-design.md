# Evaluate Result Status Accuracy & Fix with Agent

## Context

On the **Evaluate Result** card in the desktop UI (`crates/app/src/feature_view.rs`), two UX issues were identified:

1. **False-positive `Failed` badge & fixed icon:** `build_evaluate_result_summary` currently checks `upper.contains("[FAIL]") || upper.contains("FAILED")` across the entire `evaluation_report` text (including the last 1500 chars of command output and appended `## AI Review` prose). Any mention of the word `"failed"` (e.g., `0 failed`, `fixed failed test`) triggers a red `Failed` badge even when every verification command passed. In addition, the card header always renders `IconName::CheckCircle` regardless of pass/fail state.
2. **No actionable recovery when `Failed`:** When evaluation genuinely fails, the card only offers `View Diff`, `Create PR`, `Merge into Base`, and `Save as Template` — users have no one-click way to launch an agent session to investigate and fix the failing checks.

## Scope (Steps 1 + 2)

### Step 1: Accurate line-based status parsing & state-aware icon
- In `crates/app/src/feature_state.rs`, parse `evaluation_report` by lines (ignoring content inside the `## AI Review` section for command-marker checks):
  - `has_fail`: any non-empty trimmed line starts with `[FAIL]` (case-insensitive)
  - `has_pass`: any non-empty trimmed line starts with `[PASS]` (case-insensitive)
  - If `has_fail` → `(Some(false), "Failed")`
  - Else if `has_pass` → `(Some(true), "Passed")`
  - Else if `report.is_empty()` → `(None, "Pending")`
  - Else → `(None, "Report")`
- In `crates/app/src/feature_view.rs`, render the Evaluate Result header icon based on `summary.passed`:
  - `Some(true)` → `IconName::CheckCircle` with `p.status_positive_ink`
  - `Some(false)` → `IconName::XCircle` with `p.status_negative_ink`
  - `None` → `IconName::CheckCircle` with `p.text_secondary`

### Step 2: `Fix with Agent` button when `Failed`
- In `crates/core/src/feature/manager.rs`:
  - Add `pub fn build_evaluate_fix_prompt(title: &str, feature_branch: &str, base_branch: &str, evaluation_report: &str) -> String` which extracts failing `[FAIL]` sections (or falls back to the trimmed report) and builds a clear, focused prompt for an agent session to fix the failures.
  - Add `pub fn start_evaluate_fix_session(&self, id: &str, evaluation_report: &str, now_ms: i64) -> Result<String, FeatureError>` reusing the existing `brainstorm_launcher()` pattern from `start_merge_conflict_resolution`.
    - Validates non-busy feature, valid workspace directory, and available launcher.
    - Works even when `feature_branch` is empty (fixing on current workspace/base branch) — unlike merge conflict resolution, it only mentions branch context when present.
    - Uses `group_id`, `default_agent`, `default_model`, `auto_approve` from the feature.
- In `crates/app/src/feature_view.rs`:
  - Add `handle_fix_evaluate_failure(&mut self, feature_id: String, evaluation_report: String, window: &mut Window, cx: &mut Context<Self>)`.
  - On the **Evaluate Result** card action bar, render a **`Fix with Agent`** button when `summary.passed == Some(false)`. Clicking it launches the session and navigates to it.

## Out of Scope
- Adding a **Re-evaluate** backend endpoint/button (deferred to Step 3).
- Changing DB schema for `evaluation_report` / structured command results.
- Modifying the web PWA in this change.

## Step 3: `Re-evaluate` Button

- In `crates/core/src/feature/manager.rs`:
  - Add `ReEvaluateOutcome { passed: bool, report: String, commands: Vec<String> }`.
  - Add `extract_evaluate_commands_from_report(report: &str) -> Vec<String>` as a fallback when `feature.execution_policy.evaluate_commands` is empty.
  - Add `FeatureManager::re_evaluate_feature(&self, id: &str, now_ms: i64) -> Result<ReEvaluateOutcome, FeatureError>` which:
    - Reserves the feature via `ensure_not_busy_and_reserve` (no mutex held while commands run).
    - Resolves `eval_cwd` (integration worktree when present, else `feature.workspace_path`).
    - Runs commands via `sh -c` in `eval_cwd` using the same `[PASS]` / `[FAIL]` section format as the workflow engine (1500-char tail).
    - Persists `feature.evaluation_report` and `feature.updated_at_ms`, notifies listeners, and returns `ReEvaluateOutcome`.
- In `crates/app/src/feature_view.rs`:
  - Add `handle_re_evaluate_feature(&mut self, feature_id: String, cx: &mut Context<Self>)`.
  - Render a **`Re-evaluate`** button on the **Evaluate Result** card action bar (disabled while busy/running), updating `action_notice` / `action_error` and refreshing the feature list after completion.
