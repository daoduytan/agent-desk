# Feature Merge Conflict Resolution via Agent Session — Design

## Goal

When merging a feature branch into its base branch (e.g. `main`) fails due to git conflicts, `merge_feature_into_base()` continues to auto-abort so the base branch remains clean. Users gain a **Resolve with Agent** button on both Desktop GPUI and Web PWA that launches a new interactive agent session attached to the feature's workspace and group to merge `base_branch` into `feature_branch`, resolve the conflicts, verify/test, and commit so the merge can be retried safely.

## Architecture & Changes

1. **Core (`crates/core/src/feature/manager.rs`)**
   - Add `build_merge_conflict_prompt(feature_title, base_branch, feature_branch, files, has_binary, has_delete_modify) -> String`.
   - Add `FeatureManager::start_merge_conflict_resolution(&self, id: &str, conflict_files: &[String], has_binary: bool, has_delete_modify: bool, now_ms: i64) -> Result<String, FeatureError>`.
   - Reuses the existing `FeatureBrainstormLauncher` trait to launch a new interactive session in `feature.workspace_path` with `feature.group_id`, `feature.default_agent`, `feature.default_model`, and `feature.auto_approve`.
   - Validates feature is not busy, workspace exists, and `base_branch` / `feature_branch` are non-empty and distinct.
   - Does not overwrite `brainstorm_session_id` or `spec_approved`.

2. **Server (`crates/server/src/feature_routes.rs`)**
   - Add `POST /api/features/{id}/merge/resolve` (`resolve_merge_conflict_handler`).
   - Accepts optional JSON body `{ "files": string[], "hasBinary": boolean, "hasDeleteModify": boolean }`.
   - Calls `FeatureManager::start_merge_conflict_resolution` inside `spawn_blocking`.
   - Returns `200 OK` with `{ "sessionId": "<id>" }`.

3. **Desktop GPUI (`crates/app/src/feature_state.rs`, `crates/app/src/feature_view.rs`)**
   - Add `FeatureMergeConflictState` and `merge_conflict: Option<FeatureMergeConflictState>` on `FeaturesUiState`.
   - Store conflict metadata when `handle_merge_feature_branch` receives `MergeOutcome::Conflict(summary)`.
   - Clear `merge_conflict` on dismiss, feature selection change, retry merge, merge success, or resolution launch.
   - Render a **Resolve with Agent** button inside the error banner whenever `merge_conflict` is present for the selected feature.
   - Launching the session opens it via `handle_open_feature_session`.

4. **Web PWA (`web/src/lib/features.ts`, `web/src/components/FeaturesView.tsx`)**
   - Add `resolveFeatureMergeConflict(featureId, conflict)` calling `POST /api/features/{id}/merge/resolve`.
   - Render a **Resolve with Agent** button inside the `mergeConflict` alert banner.
   - On success, clear `mergeConflict`, show a notice, and open the returned session via `onOpenSession`.

## Safety & Edge Cases

- `merge_feature_into_base()` still aborts on conflict, so `main` is never left in a dirty/merging state.
- Prompt instructs the agent to work on `feature_branch` (merging `base_branch` into `feature_branch`), resolve all conflicts, run relevant tests, and commit — without force-pushing or touching unrelated files.
- Flags binary and delete/modify conflicts explicitly in the prompt when present.
- Returns `Conflict("resolver_unavailable")` if no session launcher is configured.
