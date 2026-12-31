# Implementation Plan: Evaluate Result Status Accuracy & Fix with Agent

1. **RED — Write failing unit tests:**
   - `crates/app/src/feature_state.rs`:
     - Test that `[PASS] cargo test\n0 tests failed` evaluates to `Passed` (`Some(true)`).
     - Test that `[PASS] cargo test\n\n## AI Review\nNo failed checks.` evaluates to `Passed` (`Some(true)`).
     - Test that `[PASS] fmt\n[FAIL] cargo test (exit 101)` evaluates to `Failed` (`Some(false)`).
     - Test that free-form prose containing `"failed"` without `[FAIL]` line prefix evaluates to `Report` (`None`).
   - `crates/core/src/feature/manager.rs`:
     - Test `build_evaluate_fix_prompt` includes only failing sections when `[FAIL]` lines exist and falls back to trimmed report otherwise.
     - Test `build_evaluate_fix_prompt` includes branch info when provided.
     - Test `start_evaluate_fix_session` launches a session with the fix prompt and returns its session ID.
2. **GREEN — Implement minimal changes:**
   - Update `classify_evaluation_report` helper used by `build_evaluate_result_summary` in `crates/app/src/feature_state.rs`.
   - Add `extract_failed_evaluate_sections`, `build_evaluate_fix_prompt`, and `start_evaluate_fix_session` in `crates/core/src/feature/manager.rs`.
   - Update Evaluate Result card icon and add `Fix with Agent` button + `handle_fix_evaluate_failure` in `crates/app/src/feature_view.rs`.
3. **VERIFY — Run repo checks:**
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test -p agent-desk-core feature::manager`
   - `cargo test -p agent-desk-app feature_state`
   - `cargo build --bin agent-desk`

## Step 3: `Re-evaluate`
1. **RED:** Add unit tests in `crates/core/src/feature/manager.rs` for:
   - `extract_evaluate_commands_from_report` parsing `[PASS]` / `[FAIL]` command backticks and stopping at `## AI Review`.
   - `re_evaluate_feature` running passing & failing commands, updating `feature.evaluation_report`, and returning `ReEvaluateOutcome`.
   - `re_evaluate_feature` returning `InvalidInput("no_evaluate_commands")` when no commands are configured or recorded.
2. **GREEN:** Implement `ReEvaluateOutcome`, `extract_evaluate_commands_from_report`, `re_evaluate_feature` in `crates/core/src/feature/manager.rs`, and `handle_re_evaluate_feature` + **`Re-evaluate`** button in `crates/app/src/feature_view.rs`.
3. **VERIFY:** Run `cargo fmt`, targeted tests, `cargo clippy`, and `cargo build --bin agent-desk`.
