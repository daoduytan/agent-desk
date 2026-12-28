# Feature Merge Conflict Resolution via Agent Session — Plan

1. **Core (`crates/core/src/feature/manager.rs`)**
   - Write unit tests for `build_merge_conflict_prompt` and `start_merge_conflict_resolution` (happy path, missing launcher, missing branch info, binary/delete-modify flags, does not overwrite `brainstorm_session_id`).
   - Run targeted test to verify RED.
   - Implement `build_merge_conflict_prompt` and `FeatureManager::start_merge_conflict_resolution`.
   - Verify GREEN.

2. **Server (`crates/server/src/feature_routes.rs`)**
   - Add `POST /api/features/{id}/merge/resolve` route, `ResolveMergeConflictRequest`, `ResolveMergeConflictResponse`, and `resolve_merge_conflict_handler`.
   - Add a route test verifying `200 OK` with `{ sessionId }` and error mapping when unavailable.
   - Verify `cargo test -p agent-desk-server`.

3. **Desktop GPUI (`crates/app/src/feature_state.rs`, `crates/app/src/feature_view.rs`)**
   - Add `FeatureMergeConflictState` and `merge_conflict` field on `FeaturesUiState` with clear-on-select/dismiss tests.
   - Wire `handle_merge_feature_branch` to record/clear `merge_conflict`.
   - Add `handle_resolve_merge_conflict` and **Resolve with Agent** button in the error banner.
   - Verify `cargo test -p agent-desk-app`.

4. **Web PWA (`web/src/lib/features.ts`, `web/src/components/FeaturesView.tsx`)**
   - Add `resolveFeatureMergeConflict` API client helper.
   - Add **Resolve with Agent** button in the conflict banner and wire click handler to launch & open the session.
   - Build/typecheck `web/` if tooling is present.

5. **Final Verification**
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
   - `cargo build --bin agent-desk`
