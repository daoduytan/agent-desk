# Coding Agent Local CLI Auto-Installation — Implementation Plan

**Spec:** [2026-12-23-coding-agent-cli-install-design.md](../specs/2026-12-23-coding-agent-cli-install-design.md)

## Tasks

1. **Core module (`crates/core/src/coding_agent_install.rs`) — TDD**
   - Add `pub mod coding_agent_install;` to `crates/core/src/lib.rs`.
   - Write unit tests for:
     - Catalog completeness for all 6 integrated agents and OS filtering (`darwin` vs `linux` vs `windows`).
     - Tool availability & `unavailable_reason` calculation.
     - `find_install_method_spec` rejecting unknown/manual/wrong-OS methods.
     - `TailLogBuffer` UTF-8-safe truncation and prefixing.
     - `augment_install_env` setting `NONINTERACTIVE=1`, `CI=1`, `DEBIAN_FRONTEND=noninteractive`, and deduplicating `PATH`.
     - `run_install_spec` streaming stdout+stderr lines, handling non-zero exit codes, and enforcing timeout.
   - Implement minimal code to pass all tests.

2. **App state (`crates/app/src/state.rs`) — TDD**
   - Add `available_install_tools`, `agent_install_states`, and `expanded_install_agent` fields to `AgentDeskState` / `RemoteAccessState`.
   - Add helper methods (`install_state_for`, `is_agent_installing`, `set_available_install_tools`, `apply_install_state`) and unit tests.

3. **App handlers & UI (`crates/app/src/view.rs`, `crates/app/src/remote_access_view.rs`)**
   - Refresh `available_install_tools` on startup and during `Refresh All`.
   - Add `handle_install_agent_cli(agent, method_id, cx)` running `run_install_spec` on a background thread, throttling UI updates, and triggering model + quota re-scan on success.
   - Update Coding Agents tab UI:
     - Show **Install** button / expandable method picker for uninstalled agents (and manual note + copy button for Antigravity).
     - Show installing/success/error banner and monospace log tail box inside the agent row.
     - Remove the placeholder "Local CLI auto-installation from the Go server is not yet ported" notice banner.

4. **Verification Gate**
   - Run `cargo fmt --all -- --check`
   - Run `cargo clippy --workspace --all-targets -- -D warnings`
   - Run `cargo test --workspace`
   - Run `cargo build --bin agent-desk`
