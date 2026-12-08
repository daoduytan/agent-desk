# Stage 0 — Cargo Workspace & Minimal GPUI Init Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Initialize the `agent-desk-with-rust` multi-crate Cargo workspace (`core`, `server`, `app`) with a minimal native macOS GPUI window and passing unit tests.

**Architecture:** A Cargo workspace (resolver `"2"`, Rust edition `2024`) split into three crates: `agent-desk-core` (shared domain metadata), `agent-desk-server` (placeholder server config depending on `core`), and `agent-desk-app` (binary `agent-desk` using `gpui = "0.2.2"` to render an interactive counter view backed by pure state). Each task adds one workspace member so `cargo test --workspace` stays green at every step.

**Tech Stack:** Rust (`rustc 1.95.0`, edition `2024`), Cargo Workspace (resolver `"2"`), `gpui = "0.2.2"` (crates.io, macOS Metal/AppKit).

**Spec:** [2026-12-04-workspace-init-and-roadmap-design.md](file:///Users/daotan/Documents/my-project/agent-desk-with-rust/docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md)

## Global Constraints

- Platform: macOS (native GPUI desktop app).
- Rust edition: `2024`; workspace resolver: `"2"`.
- Package & binary names: `agent-desk-core` (`crates/core`), `agent-desk-server` (`crates/server`), `agent-desk-app` (`crates/app`, binary name `agent-desk`).
- GPUI dependency: `gpui = "0.2.2"` from crates.io in `[workspace.dependencies]`; do **not** add `gpui-component`, `tokio`, `axum`, or `rusqlite` in Stage 0.
- Do not modify any files in `../agent-manager`.
- Do not create `web/` in Stage 0 (deferred to Stage 3).

## Review Focus

1. `ServerConfig::local_url()` on wildcard bind hosts (`"0.0.0.0"`, `"::"`) must produce `http://localhost:<port>` rather than an unclickable wildcard URL, and must bracket IPv6 literals (e.g., `"::1"` → `http://[::1]:7420`) — pinned in Task 2.
2. `ServerConfig::validate()` must reject `port == 0` and blank/whitespace `host` values with a clear error instead of accepting invalid bind configs — pinned in Task 2.
3. `AppInfo::default_data_dir()` must cleanly join paths with trailing slashes or an empty base path without duplicating separators — pinned in Task 1.
4. `AgentDeskState::increment()` must use saturating arithmetic so incrementing at `u64::MAX` never panics in debug mode — pinned in Task 3.
5. Launching the GPUI binary on macOS must bring the window to front (`cx.activate(true)`) and exit cleanly when the last window closes (`cx.on_window_closed`) — pinned in Task 3.

---

### Task 1: Workspace Root & `agent-desk-core` Crate

**Files:**
- Create: `.gitignore`
- Create: `Cargo.toml`
- Create: `crates/core/Cargo.toml`
- Create: `crates/core/src/lib.rs`

**Interfaces:**
- Consumes: none
- Produces (in `agent_desk_core`):
  - `pub struct AppInfo { pub name: &'static str, pub version: &'static str, pub default_data_dir_name: &'static str }`
  - `impl Default for AppInfo` (`name: "Agent Desk"`, `version: env!("CARGO_PKG_VERSION")`, `default_data_dir_name: ".agent-manager"`)
  - `impl AppInfo { pub fn default_data_dir(&self, home_dir: &Path) -> PathBuf }`

- [ ] **Step 1: Create `.gitignore`, root `Cargo.toml`, and `crates/core/Cargo.toml`**

Create `.gitignore` ignoring `/target`, `.DS_Store`, `*.swp`, and `.env`.
Create root `Cargo.toml` with:
- `[workspace]` setting `resolver = "2"` and `members = ["crates/core"]`
- `[workspace.package]` setting `version = "0.1.0"` and `edition = "2024"`
- `[workspace.dependencies]` (empty for now; `gpui` added in Task 3)

Create `crates/core/Cargo.toml` with `name = "agent-desk-core"`, `version.workspace = true`, `edition.workspace = true`, and no external dependencies.

- [ ] **Step 2: Write the failing unit tests in `crates/core/src/lib.rs`**

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    #[test]
    fn default_app_info_matches_spec() {
        let info = AppInfo::default();
        assert_eq!(info.name, "Agent Desk");
        assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(info.default_data_dir_name, ".agent-manager");
    }

    #[test]
    fn default_data_dir_joins_home_cleanly() {
        let info = AppInfo::default();
        assert_eq!(
            info.default_data_dir(Path::new("/Users/dev")),
            PathBuf::from("/Users/dev/.agent-manager")
        );
        assert_eq!(
            info.default_data_dir(Path::new("/Users/dev/")),
            PathBuf::from("/Users/dev/.agent-manager")
        );
        assert_eq!(
            info.default_data_dir(Path::new("")),
            PathBuf::from(".agent-manager")
        );
    }
}
```

- [ ] **Step 3: Run test to verify it fails**

Run: `cargo test -p agent-desk-core`
Expected: FAIL with compile error (`cannot find type AppInfo`).

- [ ] **Step 4: Implement `AppInfo` in `crates/core/src/lib.rs`**

Define `#[derive(Debug, Clone, PartialEq, Eq)] pub struct AppInfo` with fields `name`, `version`, `default_data_dir_name`, `impl Default for AppInfo`, and `pub fn default_data_dir(&self, home_dir: &Path) -> PathBuf` using `home_dir.join(self.default_data_dir_name)`.

- [ ] **Step 5: Run tests to verify they pass**

Run: `cargo test --workspace`
Expected: PASS (`2 passed; 0 failed` in `agent-desk-core`).

- [ ] **Step 6: Commit**

```bash
git add .gitignore Cargo.toml crates/core/Cargo.toml crates/core/src/lib.rs docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md docs/superpowers/plans/2026-12-08-stage0-workspace-init.md
git commit -m "chore: init workspace root and agent-desk-core crate"
```

---

### Task 2: `agent-desk-server` Crate

**Files:**
- Modify: `Cargo.toml` (add `"crates/server"` to `workspace.members`)
- Create: `crates/server/Cargo.toml`
- Create: `crates/server/src/lib.rs`

**Interfaces:**
- Consumes: `agent_desk_core::AppInfo`
- Produces (in `agent_desk_server`):
  - `pub const DEFAULT_HOST: &str = "0.0.0.0";`
  - `pub const DEFAULT_PORT: u16 = 7420;`
  - `pub struct ServerConfig { pub host: String, pub port: u16 }`
  - `impl Default for ServerConfig` (`host: DEFAULT_HOST.to_string()`, `port: DEFAULT_PORT`)
  - `impl ServerConfig`:
    - `pub fn bind_addr(&self) -> String`
    - `pub fn local_url(&self) -> String`
    - `pub fn validate(&self) -> Result<(), String>`
    - `pub fn banner(&self, app_info: &AppInfo) -> String`

- [ ] **Step 1: Register `crates/server` in root `Cargo.toml` and create `crates/server/Cargo.toml`**

Add `"crates/server"` to `workspace.members` in `Cargo.toml`.
Create `crates/server/Cargo.toml` with `name = "agent-desk-server"`, `version.workspace = true`, `edition.workspace = true`, and dependency `agent-desk-core = { path = "../core" }`. No external dependencies.

- [ ] **Step 2: Write the failing unit tests in `crates/server/src/lib.rs`**

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::AppInfo;

    #[test]
    fn default_config_uses_port_7420_and_validates() {
        let cfg = ServerConfig::default();
        assert_eq!(cfg.host, "0.0.0.0");
        assert_eq!(cfg.port, 7420);
        assert_eq!(cfg.bind_addr(), "0.0.0.0:7420");
        assert_eq!(cfg.local_url(), "http://localhost:7420");
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn local_url_handles_wildcard_and_ipv6_hosts() {
        let ipv6_any = ServerConfig { host: "::".into(), port: 8080 };
        assert_eq!(ipv6_any.local_url(), "http://localhost:8080");

        let ipv6_loopback = ServerConfig { host: "::1".into(), port: 8080 };
        assert_eq!(ipv6_loopback.local_url(), "http://[::1]:8080");
        assert_eq!(ipv6_loopback.bind_addr(), "[::1]:8080");

        let lan = ServerConfig { host: "127.0.0.1".into(), port: 7420 };
        assert_eq!(lan.local_url(), "http://127.0.0.1:7420");
    }

    #[test]
    fn validate_rejects_zero_port_and_blank_host() {
        let zero_port = ServerConfig { host: "0.0.0.0".into(), port: 0 };
        assert!(zero_port.validate().is_err());

        let blank_host = ServerConfig { host: "   ".into(), port: 7420 };
        assert!(blank_host.validate().is_err());
    }

    #[test]
    fn banner_includes_app_name_and_local_url() {
        let info = AppInfo::default();
        let cfg = ServerConfig::default();
        let text = cfg.banner(&info);
        assert!(text.contains("Agent Desk"));
        assert!(text.contains("http://localhost:7420"));
    }
}
```

- [ ] **Step 3: Run test to verify it fails**

Run: `cargo test -p agent-desk-server`
Expected: FAIL with compile error (`cannot find type ServerConfig`).

- [ ] **Step 4: Implement `ServerConfig` in `crates/server/src/lib.rs`**

Define `DEFAULT_HOST`, `DEFAULT_PORT`, `#[derive(Debug, Clone, PartialEq, Eq)] pub struct ServerConfig`, `Default`, `bind_addr` (wrapping IPv6 hosts containing `:` in `[...]`), `local_url` (mapping trimmed `"0.0.0.0"` or `"::"` to `"localhost"`, bracketing other IPv6 hosts), `validate` (rejecting empty trimmed `host` or `port == 0`), and `banner(&self, app_info: &AppInfo) -> String` formatting `"{} v{} — {}"`.

- [ ] **Step 5: Run tests to verify they pass**

Run: `cargo test --workspace`
Expected: PASS (`2 passed` in `agent-desk-core`, `4 passed` in `agent-desk-server`).

- [ ] **Step 6: Commit**

```bash
git add Cargo.toml crates/server/Cargo.toml crates/server/src/lib.rs
git commit -m "chore: add agent-desk-server placeholder crate"
```

---

### Task 3: `agent-desk-app` Binary with Minimal GPUI `0.2.2` Window

**Files:**
- Modify: `Cargo.toml` (add `"crates/app"` to `workspace.members` and `gpui = "0.2.2"` to `[workspace.dependencies]`)
- Create: `crates/app/Cargo.toml`
- Create: `crates/app/src/view.rs`
- Create: `crates/app/src/main.rs`

**Interfaces:**
- Consumes: `agent_desk_core::AppInfo`, `agent_desk_server::ServerConfig`, `gpui` (`0.2.2`)
- Produces (in `crates/app/src/view.rs`):
  - `pub struct AgentDeskState { pub app_info: AppInfo, pub server_config: ServerConfig, pub click_count: u64 }`
  - `impl AgentDeskState`:
    - `pub fn new(app_info: AppInfo, server_config: ServerConfig) -> Self`
    - `pub fn increment(&mut self)`
    - `pub fn reset(&mut self)`
    - `pub fn counter_label(&self) -> String`
  - `pub struct AgentDeskView { state: AgentDeskState }` with `pub fn new(state: AgentDeskState) -> Self` and `impl gpui::Render for AgentDeskView`

- [ ] **Step 1: Register `crates/app` and `gpui = "0.2.2"` in `Cargo.toml` and create `crates/app/Cargo.toml`**

In root `Cargo.toml`:
- Add `"crates/app"` to `workspace.members`
- Add `gpui = "0.2.2"` under `[workspace.dependencies]`

Create `crates/app/Cargo.toml`:
- `name = "agent-desk-app"`, `version.workspace = true`, `edition.workspace = true`
- `[[bin]]` with `name = "agent-desk"` and `path = "src/main.rs"`
- Dependencies: `gpui.workspace = true`, `agent-desk-core = { path = "../core" }`, `agent-desk-server = { path = "../server" }`

- [ ] **Step 2: Write the failing unit tests for `AgentDeskState` in `crates/app/src/view.rs` and wire `mod view;` in `crates/app/src/main.rs`**

Add a minimal stub `fn main() {}` + `mod view;` in `crates/app/src/main.rs`, and add these tests in `crates/app/src/view.rs`:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::AppInfo;
    use agent_desk_server::ServerConfig;

    #[test]
    fn counter_increments_and_resets() {
        let mut state = AgentDeskState::new(AppInfo::default(), ServerConfig::default());
        assert_eq!(state.click_count, 0);
        assert_eq!(state.counter_label(), "Clicks: 0");

        state.increment();
        state.increment();
        assert_eq!(state.click_count, 2);
        assert_eq!(state.counter_label(), "Clicks: 2");

        state.reset();
        assert_eq!(state.click_count, 0);
        assert_eq!(state.counter_label(), "Clicks: 0");
    }

    #[test]
    fn counter_saturates_at_u64_max() {
        let mut state = AgentDeskState::new(AppInfo::default(), ServerConfig::default());
        state.click_count = u64::MAX;
        state.increment();
        assert_eq!(state.click_count, u64::MAX);
    }
}
```

- [ ] **Step 3: Run test to verify it fails**

Run: `cargo test -p agent-desk-app`
Expected: FAIL with compile error (`cannot find type AgentDeskState`).

- [ ] **Step 4: Implement `AgentDeskState` and `AgentDeskView` (`impl Render`) in `crates/app/src/view.rs`**

- Implement `AgentDeskState` with `saturating_add(1)` in `increment()`, `click_count = 0` in `reset()`, and `format!("Clicks: {}", self.click_count)` in `counter_label()`.
- Implement `AgentDeskView` wrapping `AgentDeskState` and `impl Render for AgentDeskView`:
  - Full-size dark flex column container (`bg(rgb(0x18181b))`, centered content, padding, vertical gap).
  - Header showing `self.state.app_info.name` + `v{version}` and a subtitle showing `Server planned at {local_url}` from `self.state.server_config.local_url()`.
  - Interactive row displaying `self.state.counter_label()`, a primary button (`id("increment-btn")`, label `"+1 Click"`, `.on_click(cx.listener(|this, _event, _window, cx| { this.state.increment(); cx.notify(); }))`), and a secondary button (`id("reset-btn")`, label `"Reset"`, calling `this.state.reset(); cx.notify();`).

- [ ] **Step 5: Implement `main()` in `crates/app/src/main.rs`**

Launch GPUI using `gpui::Application::new().run(|cx: &mut App| { ... })`:
- Register `cx.on_window_closed(|cx| { if cx.windows().is_empty() { cx.quit(); } }).detach();` so closing the window exits cleanly on macOS.
- Compute centered window bounds `Bounds::centered(None, size(px(720.0), px(480.0)), cx)`.
- Open a window via `cx.open_window(WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), titlebar: Some(TitlebarOptions { title: Some(app_info.name.into()), ..Default::default() }), ..Default::default() }, |_, cx| cx.new(|_| AgentDeskView::new(AgentDeskState::new(app_info, server_config))))`.
- Call `cx.activate(true)` so the native window comes to the foreground on macOS.

- [ ] **Step 6: Run workspace tests and build the `agent-desk` binary**

Run:
```bash
cargo test --workspace
cargo build --bin agent-desk
```
Expected:
- All unit tests pass (`agent-desk-core`: 2, `agent-desk-server`: 4, `agent-desk-app`: 2).
- `target/debug/agent-desk` compiles cleanly with 0 errors and 0 warnings.

- [ ] **Step 7: Commit**

```bash
git add Cargo.toml Cargo.lock crates/app/Cargo.toml crates/app/src/main.rs crates/app/src/view.rs
git commit -m "feat: add minimal GPUI desktop app in agent-desk-app"
```
