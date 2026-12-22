# macOS Installer & Auto-Update Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Package `Agent Desk` as a standalone macOS Apple Silicon `.app` bundle + `.dmg` installer (+ `.zip` & `latest.json`) with login-shell `PATH` hydration, and add a pure-Rust + GPUI 1-click self-updater backed by GitHub Releases.

**Architecture:** Packaging uses built-in macOS tools (`swift` CoreGraphics, `sips`, `iconutil`, `codesign`, `ditto`, `hdiutil`, `/usr/libexec/PlistBuddy`) driven by `scripts/package-macos.sh`, sharing a single `Info.plist` source with `crates/app/build.rs`. Runtime shell `PATH` hydration and update domain/staging/atomic-swap logic live purely in `crates/core` (`shell_env`, `updater`, `settings_store`), HTTPS streaming transport lives in `crates/server` (`update_bridge`), and pure UI state + GPUI widgets live in `crates/app` (`update_state`, `update_view`, wired into `main.rs`, `sidebar_view.rs`, `remote_access_view.rs`, `view.rs`).

**Tech Stack:** Rust Edition 2024, GPUI 0.2.2, `rusqlite` (bundled), `sha2` 0.10, `reqwest` 0.12 (`rustls-tls`), `tokio` 1, macOS CLI toolchain (`swift`, `sips`, `iconutil`, `codesign`, `ditto`, `hdiutil`, `PlistBuddy`), Vite/React PWA (`web/dist/`).

**Spec:** [docs/superpowers/specs/2026-12-22-macos-installer-and-auto-update-design.md](../specs/2026-12-22-macos-installer-and-auto-update-design.md)

## Global Constraints

- Target platform: macOS 13.0+ (`LSMinimumSystemVersion = 13.0`), Apple Silicon (`arm64`) only.
- Bundle ID: keep existing canonical `com.agentdesk.desktop` across `crates/app/assets/Info.plist` and `Agent Desk.app/Contents/Info.plist`; preserve `NSMicrophoneUsageDescription` and `NSSpeechRecognitionUsageDescription` (Voice 5D-2) alongside `NSLocalNetworkUsageDescription`.
- Zero new external crates or third-party packagers: reuse workspace `sha2 = "0.10"`, `reqwest = "0.12"`, `tokio = "1"`, `libc = "0.2"`. No `cargo-bundle`, `cargo-packager`, `create-dmg`, or `Sparkle.framework`.
- Crate dependency boundaries (`AGENTS.md` §2): `crates/core` MUST NOT depend on `gpui`, `reqwest`, `tokio`, or `axum`; `crates/server` MUST NOT depend on `gpui`.
- Rust Edition 2024 safety: `unsafe { std::env::set_var("PATH", ...) }` MUST run on the main thread strictly before `Application::new()` or any thread spawn.
- Desktop UI copy: English throughout, 100% `ThemeTokens` + embedded Lucide SVGs (`IconName::Download`, `IconName::RefreshCw`, `IconName::ExternalLink`, `IconName::CheckCircle`, `IconName::AlertTriangle`); all new `ComposerInput` entities registered in `sync_all_input_themes`.
- Persistence: user data at `~/.agent-desk/state.db` and `~/.agent-manager/hub.db` (read-only) must never be touched by packaging or bundle swap; update settings stored in `state.db` (`setting/app_update_settings_v1`).
- Verification gates (`AGENTS.md` §4): `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk` (prefix `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` if `xcode-select` points at `CommandLineTools`).

## Review Focus

- **Noisy, `fish`, or hanging user shell rc at GUI startup:** `.zshrc` printing banners/MOTD, `fish` list-style `$PATH`, or a shell stalling >2.5s must not corrupt `PATH`, hang app launch, or leave orphan shell processes; fallback macOS tool directories still merge cleanly. *(Pinned in Task 1)*
- **Invalid, wrong-arch, insecure, or tampered release manifests/archives:** `schema > 1`, `arch != "arm64"`, non-HTTPS `downloadUrl`/`dmgUrl`, HTTPS→HTTP redirect downgrade, invalid repo slug (`../`), oversized payload, or SHA-256 mismatch must fail before touching `/Applications/Agent Desk.app` and clean up temp files. *(Pinned in Tasks 3 & 4)*
- **Malformed or symlink-escaping `.zip` bundles:** Extracted `.zip` containing zero/multiple `.app` bundles, missing `Contents/Info.plist`, non-executable binary, or symlinks escaping the staging root must be rejected before spawning the swap helper or quitting the app. *(Pinned in Task 3)*
- **Spaces in bundle path & live-process exit race during swap:** `/Applications/Agent Desk.app` contains spaces and may take several seconds to flush `cx.on_app_quit`; the swap script must single-quote all paths, abort untouched if `$OLD_PID` stays alive past 20s, and roll back `$BACKUP` to `$TARGET` if moving `$STAGED_APP` fails. *(Pinned in Task 3)*
- **Dev runs vs packaged `.app` parity (`Info.plist` & install mode):** `cargo run` must keep embedded version-synced `__TEXT,__info_plist` (Voice/STT works) and report `ManualDownloadOnly` so dev binaries are never overwritten, while `AGENT_DESK_BUNDLE_BUILD=1` omits `__TEXT,__info_plist` so `Agent Desk.app/Contents/Info.plist` is authoritative and Hardened Runtime signing passes `entitlements.plist`. *(Pinned in Tasks 2 & 3)*

---

## File Map

| Path | Action | Responsibility |
| :--- | :--- | :--- |
| `crates/core/src/shell_env.rs` | Create | Login-shell `PATH` probe (timeout + `killpg`), marker extraction, macOS fallback dir merge |
| `crates/core/src/updater.rs` | Create | `UpdateSettings`, `SemVer`, `UpdateManifest`, `UpdateHttpTransport`, `InstallCapability`, SHA-256 verify, `ditto` staging verify, atomic swap script generator & spawner |
| `crates/core/src/settings_store.rs` | Modify | Persist/load `UpdateSettings` at `setting/app_update_settings_v1` |
| `crates/core/src/lib.rs` | Modify | Export `pub mod shell_env;` and `pub mod updater;` |
| `crates/core/Cargo.toml` | Modify | Add `sha2.workspace = true` |
| `crates/server/src/update_bridge.rs` | Create | `ReqwestUpdateTransport` (HTTPS-only cross-origin redirects, bounded text fetch, streaming file download with progress) |
| `crates/server/src/lib.rs` | Modify | Export `pub mod update_bridge;` and `pub use update_bridge::ReqwestUpdateTransport;` |
| `crates/app/assets/Info.plist` | Modify | Single source of truth for macOS bundle metadata + Mic/Speech/Local Network TCC keys |
| `crates/app/build.rs` | Modify | Sync `CARGO_PKG_VERSION` into `OUT_DIR/Info.plist` for dev runs; skip `-sectcreate` when `AGENT_DESK_BUNDLE_BUILD=1` |
| `packaging/macos/entitlements.plist` | Create | Hardened Runtime entitlements (`com.apple.security.device.audio-input = true`) for optional Developer ID signing |
| `packaging/macos/render_icon.swift` | Create | CoreGraphics vector renderer matching `web/public/favicon.svg` at 1024×1024 PNG |
| `packaging/macos/README-First-Launch.txt` | Create | Bilingual (VI + EN) first-launch Gatekeeper note bundled inside `.dmg` |
| `scripts/package-macos.sh` | Create | End-to-end macOS `arm64` build & packaging script (`.app`, `.dmg`, `.zip`, `latest.json`, `--install`, optional Developer ID + notarize) |
| `.gitignore` | Modify | Add `/dist` |
| `crates/app/src/update_state.rs` | Create | Pure `AppUpdateState`, `UpdateUiStatus`, `UpdateBackgroundEvent`, UI formatting/visibility helpers |
| `crates/app/src/update_view.rs` | Create | `impl AgentDeskView` methods for update banner, `Settings → General` App Updates card, background check/download/apply handlers |
| `crates/app/src/main.rs` | Modify | Call `shell_env` hydration strictly before `Application::new()`; declare `mod update_state; mod update_view;` |
| `crates/app/src/sidebar_view.rs` | Modify | Render subtle `IconName::Download` update badge in sidebar footer when update is available/downloading |
| `crates/app/src/remote_access_view.rs` | Modify | Append `self.render_app_updates_section(p, cx)` inside `append_general_tab` |
| `crates/app/src/view.rs` | Modify | Wire `AppUpdateState`, `update_repo_input`, `update_transport`, auto-check timer, background channel poll, top update banner, and `sync_all_input_themes` |

---

### Task 1: GUI Login-Shell `PATH` Hydration

**Files:**
- Create: `crates/core/src/shell_env.rs`
- Modify: `crates/core/src/lib.rs:1-45`
- Modify: `crates/app/src/main.rs:345-365`

**Interfaces:**
- Consumes: `libc` (workspace dependency already in `crates/core/Cargo.toml`)
- Produces (`agent_desk_core::shell_env`):
  - `pub const SKIP_SHELL_ENV_VAR: &str = "AGENT_DESK_SKIP_SHELL_ENV";`
  - `pub const DEFAULT_SHELL_PROBE_TIMEOUT: Duration = Duration::from_millis(2500);`
  - `pub fn should_hydrate_shell_path(stdin_is_terminal: bool, skip_env: Option<&str>, current_path: Option<&str>) -> bool`
  - `pub fn shell_probe_command(shell_path: Option<&str>) -> (PathBuf, Vec<String>)`
  - `pub fn extract_marked_path(stdout: &[u8]) -> Option<String>`
  - `pub fn default_macos_fallback_dirs(home_dir: &Path) -> Vec<PathBuf>`
  - `pub fn merge_path_entries(probed: Option<&str>, existing: Option<&str>, fallbacks: &[PathBuf]) -> String`
  - `pub fn probe_login_shell_path(shell_path: Option<&str>, timeout: Duration) -> Option<String>`
  - `pub fn resolve_gui_shell_path(home_dir: &Path, stdin_is_terminal: bool, skip_env: Option<&str>, shell_path: Option<&str>, current_path: Option<&str>) -> Option<String>`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/shell_env.rs` and export module in `crates/core/src/lib.rs`**

Add `pub mod shell_env;` to `crates/core/src/lib.rs` and create `crates/core/src/shell_env.rs` with stub signatures and these tests covering Review Focus #1:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_hydrate_skips_when_opt_out_or_rich_terminal_path() {
        assert!(!should_hydrate_shell_path(false, Some("1"), Some("/usr/bin:/bin")));
        assert!(!should_hydrate_shell_path(false, Some("true"), Some("/usr/bin:/bin")));
        assert!(!should_hydrate_shell_path(
            true,
            None,
            Some("/opt/homebrew/bin:/usr/bin:/bin")
        ));
        assert!(should_hydrate_shell_path(
            false,
            None,
            Some("/usr/bin:/bin:/usr/sbin:/sbin")
        ));
        assert!(should_hydrate_shell_path(
            true,
            None,
            Some("/usr/bin:/bin:/usr/sbin:/sbin")
        ));
        assert!(should_hydrate_shell_path(false, None, None));
    }

    #[test]
    fn shell_probe_command_handles_zsh_bash_fish_and_unknown() {
        let (zsh_bin, zsh_args) = shell_probe_command(Some("/bin/zsh"));
        assert_eq!(zsh_bin, PathBuf::from("/bin/zsh"));
        assert_eq!(&zsh_args[..2], &["-l", "-i"]);
        assert!(zsh_args[3].contains("\"$PATH\""));

        let (fish_bin, fish_args) = shell_probe_command(Some("/opt/homebrew/bin/fish"));
        assert_eq!(fish_bin, PathBuf::from("/opt/homebrew/bin/fish"));
        assert!(fish_args[3].contains("string join ':' $PATH"));

        let (fallback_bin, _) = shell_probe_command(Some("/usr/bin/tcsh"));
        assert_eq!(fallback_bin, PathBuf::from("/bin/zsh"));
    }

    #[test]
    fn extract_marked_path_ignores_motd_and_uses_last_marker_pair() {
        let noisy = b"Welcome to zsh!\n__AGENT_DESK_PATH_START__/old__AGENT_DESK_PATH_END__\n\
                      banner\n__AGENT_DESK_PATH_START__/opt/homebrew/bin:/usr/bin\n__AGENT_DESK_PATH_END__\nbye";
        assert_eq!(
            extract_marked_path(noisy).as_deref(),
            Some("/opt/homebrew/bin:/usr/bin")
        );
        assert_eq!(extract_marked_path(b"no markers here"), None);
    }

    #[test]
    fn merge_path_entries_preserves_priority_and_deduplicates() {
        let merged = merge_path_entries(
            Some("/Users/u/.nvm/bin:/opt/homebrew/bin:"),
            Some("/usr/bin:/opt/homebrew/bin:/bin"),
            &[
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/Users/u/.local/bin"),
            ],
        );
        assert_eq!(
            merged,
            "/Users/u/.nvm/bin:/opt/homebrew/bin:/usr/bin:/bin:/Users/u/.local/bin"
        );
    }

    #[test]
    fn probe_command_timeout_kills_hanging_shell_quickly() {
        let start = std::time::Instant::now();
        let res = probe_command_with_timeout(
            Path::new("/bin/sh"),
            &["-c".to_string(), "sleep 30".to_string()],
            Duration::from_millis(150),
        );
        assert_eq!(res, None);
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p agent-desk-core shell_env`
Expected: FAIL (stub `todo!()` or assertion failure).

- [ ] **Step 3: Implement `crates/core/src/shell_env.rs`**

Implement all exported functions in `crates/core/src/shell_env.rs`:
- Markers: `__AGENT_DESK_PATH_START__` and `__AGENT_DESK_PATH_END__`.
- System-only set for `should_hydrate_shell_path`: `["/usr/bin", "/bin", "/usr/sbin", "/sbin"]`.
- Supported shells: basename in `["zsh", "bash", "sh", "ksh"]` (POSIX `"$PATH"`) and `"fish"` (`(string join ':' $PATH)`); anything else defaults to `/bin/zsh`.
- `probe_command_with_timeout`: spawn via `std::os::unix::process::CommandExt::process_group(0)` with `stdin(Stdio::null())`, `stdout(Stdio::piped())`, `stderr(Stdio::null())`; drain stdout on a short-lived reader thread (avoid pipe-buffer deadlock), poll `try_wait()` until `timeout`; on timeout call `unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) }` and `wait()` to reap cleanly.
- `default_macos_fallback_dirs(home_dir)`: filter existing directories from `[home/.local/bin, home/.cargo/bin, home/.volta/bin, home/.bun/bin, home/.npm-global/bin, /opt/homebrew/bin, /opt/homebrew/sbin, /usr/local/bin, /usr/local/sbin]`.
- `resolve_gui_shell_path`: returns `None` when `!should_hydrate_shell_path(...)`, else calls `probe_login_shell_path(shell_path, DEFAULT_SHELL_PROBE_TIMEOUT)` and merges with `current_path` + `default_macos_fallback_dirs(home_dir)`.

- [ ] **Step 4: Wire pre-`Application::new()` call into `crates/app/src/main.rs`**

At the top of `run_gui_app(overrides: GuiLaunchOverrides)` in `crates/app/src/main.rs`, strictly **before** `Application::new()`:
- Resolve `home_dir = resolve_home_dir()`, `stdin_is_terminal = std::io::stdin().is_terminal()`.
- Call `agent_desk_core::shell_env::resolve_gui_shell_path(...)`.
- If `Some(merged_path)` is returned, update `PATH` with an explicit `// SAFETY: run_gui_app executes on the main thread before Application::new() or any worker thread is spawned.` comment around `unsafe { std::env::set_var("PATH", merged_path) }`.

- [ ] **Step 5: Run tests to verify pass**

Run: `cargo test -p agent-desk-core shell_env && cargo test -p agent-desk-app`
Expected: PASS (0 failures).

- [ ] **Step 6: Commit**

```bash
git add crates/core/src/shell_env.rs crates/core/src/lib.rs crates/app/src/main.rs
git commit -m "feat(core,app): hydrate login-shell PATH when launched as macOS GUI app"
```

---

### Task 2: Unified macOS `Info.plist`, Hardened Runtime Entitlements, Icon Renderer & Packaging Script

**Files:**
- Modify: `crates/app/assets/Info.plist`
- Modify: `crates/app/build.rs`
- Create: `packaging/macos/entitlements.plist`
- Create: `packaging/macos/render_icon.swift`
- Create: `packaging/macos/README-First-Launch.txt`
- Create: `scripts/package-macos.sh`
- Modify: `.gitignore`

**Interfaces:**
- Consumes: workspace version in root `Cargo.toml`, `web/package.json` (`npm run build`), `web/public/favicon.svg` geometry, `crates/app/assets/Info.plist`
- Produces:
  - Env var contract for `crates/app/build.rs`: `AGENT_DESK_BUNDLE_BUILD=1` skips `-Wl,-sectcreate,__TEXT,__info_plist,...`
  - Compile-time env var passed to `cargo build --release`: `AGENT_DESK_UPDATE_REPO` (optional `owner/repo`)
  - `scripts/package-macos.sh` outputting `dist/Agent Desk.app`, `dist/Agent-Desk-<version>-arm64.dmg`, `dist/Agent-Desk-<version>-arm64.zip`, `dist/latest.json` (schema v1 matching Task 3's `UpdateManifest`)

- [ ] **Step 1: Update `crates/app/assets/Info.plist` as the single source of truth**

Keep `CFBundleIdentifier = com.agentdesk.desktop`, `NSMicrophoneUsageDescription`, and `NSSpeechRecognitionUsageDescription` intact, and add:
- `CFBundleExecutable` = `agent-desk`
- `CFBundleIconFile` = `AppIcon`
- `LSMinimumSystemVersion` = `13.0`
- `NSHighResolutionCapable` = `<true/>`
- `LSApplicationCategoryType` = `public.app-category.developer-tools`
- `NSLocalNetworkUsageDescription` = `Agent Desk runs a local server so your phone and local tools can connect on your network.`

- [ ] **Step 2: Update `crates/app/build.rs` to sync version in `OUT_DIR` and honor `AGENT_DESK_BUNDLE_BUILD=1`**

In `crates/app/build.rs`:
- Emit `println!("cargo:rerun-if-env-changed=AGENT_DESK_BUNDLE_BUILD");` and `println!("cargo:rerun-if-env-changed=AGENT_DESK_UPDATE_REPO");`.
- If `env::var("AGENT_DESK_BUNDLE_BUILD").as_deref() == Ok("1")`, return early without emitting `-Wl,-sectcreate,__TEXT,__info_plist,...`.
- Otherwise, read `assets/Info.plist`, replace the `<key>CFBundleShortVersionString</key>` value with `env!("CARGO_PKG_VERSION")` (from `env::var("CARGO_PKG_VERSION")`), write to `OUT_DIR/Info.plist`, and link `-Wl,-sectcreate,__TEXT,__info_plist,<out_plist_path>`.

- [ ] **Step 3: Create `packaging/macos/entitlements.plist`, `packaging/macos/render_icon.swift`, `packaging/macos/README-First-Launch.txt`, and ignore `/dist`**

- `packaging/macos/entitlements.plist`: standard Apple plist dict with `<key>com.apple.security.device.audio-input</key><true/>`.
- `packaging/macos/render_icon.swift`: takes `<output_png_path>` arg; renders a 1024×1024 RGBA transparent PNG using `CoreGraphics` + `ImageIO` matching the exact 128×128 vector shapes and colors of `web/public/favicon.svg` (outer rounded rect `#0e1015`, inner bordered rounded rect `#171a22` with `#f8fafc` 22% stroke, white `>_` strokes with round caps/joins, amber circle `#f59e0b` at `(94, 36)` r=`7`, scaled cleanly with ~10% macOS HIG icon margin).
- `packaging/macos/README-First-Launch.txt`: concise Vietnamese + English instructions covering dragging `Agent Desk.app` into `Applications` and first-launch Gatekeeper approval (*System Settings → Privacy & Security → Open Anyway* or `xattr -dr com.apple.quarantine "/Applications/Agent Desk.app"`).
- `.gitignore`: append `/dist`.

- [ ] **Step 4: Create `scripts/package-macos.sh` (`chmod +x`)**

Implement `scripts/package-macos.sh` (`#!/usr/bin/env bash`, `set -euo pipefail`) supporting:
- Flags: `--install`, `--skip-web`, `--repo <owner/repo>`, `--notes <text>`, `--notes-file <path>`, `--out-dir <path>`, `--help`.
- Version read from root `Cargo.toml` `[workspace.package]` (`version = "..."`). Reject non-`arm64` host unless `ALLOW_NON_ARM64=1`.
- Auto-set `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` only for `cargo` if `xcode-select -p` points to `CommandLineTools` and Xcode.app exists.
- Run `(cd web && npm run build)` unless `--skip-web`; assert `web/dist/index.html` exists.
- Run `AGENT_DESK_BUNDLE_BUILD=1` (+ optional `AGENT_DESK_UPDATE_REPO="$REPO"`) `cargo build --release --bin agent-desk`.
- Generate `AppIcon.icns` in a `mktemp -d` workdir (cleaned up via `trap`) using `swift packaging/macos/render_icon.swift`, `sips` for all 10 iconset sizes (`16`, `32`, `128`, `256`, `512` × `1x`/`2x`), and `iconutil -c icns`.
- Assemble `dist/Agent Desk.app/Contents/{MacOS/agent-desk, Resources/AppIcon.icns, Info.plist}` using `crates/app/assets/Info.plist` + `/usr/libexec/PlistBuddy` to set `CFBundleShortVersionString` = `$VERSION` and `CFBundleVersion` = `${BUILD_NUMBER:-$VERSION}`.
- Sign:
  - If `${CODESIGN_IDENTITY:-}` is non-empty: `codesign --force --deep --options runtime --entitlements packaging/macos/entitlements.plist --timestamp --sign "$CODESIGN_IDENTITY" "$APP_BUNDLE"`.
  - Else: `codesign --force --deep --sign - "$APP_BUNDLE"`.
  - Always verify: `codesign --verify --deep --strict "$APP_BUNDLE"`.
- Create `dist/Agent-Desk-${VERSION}-arm64.zip` via `ditto -c -k --sequesterRsrc --keepParent "$APP_BUNDLE" "$ZIP_PATH"`; compute `SHA256` (`shasum -a 256`) and `SIZE_BYTES` (`stat -f%z`).
- Create `dist/Agent-Desk-${VERSION}-arm64.dmg` via `hdiutil create -volname "Agent Desk ${VERSION}" -srcfolder "$DMG_STAGING" -ov -format UDZO "$DMG_PATH"` where `$DMG_STAGING` contains `Agent Desk.app`, `Applications -> /Applications`, and `README-First-Launch.txt`.
- Optional notarization when both `CODESIGN_IDENTITY` and `NOTARYTOOL_PROFILE` are set (`xcrun notarytool submit ... --wait` + `xcrun stapler staple "$DMG_PATH"`).
- Write `dist/latest.json` (valid JSON via `/usr/bin/python3 -c` so notes with quotes/newlines escape cleanly!) containing `schema: 1`, `version`, `tag: "v${VERSION}"`, `arch: "arm64"`, `publishedAt` (UTC ISO-8601), `notes`, `downloadUrl`, `dmgUrl`, `sha256`, `sizeBytes`. If `--repo` / `AGENT_DESK_UPDATE_REPO` was unset, emit `OWNER/REPO` placeholder URLs and print a clear warning.
- If `--install`: verify no running `agent-desk` process is executing from `/Applications/Agent Desk.app` (fail with clear quit instruction if active), then atomically stage & swap into `/Applications/Agent Desk.app`.
- Print summary of all 4 artifacts, SHA-256, and sample `gh release create` command.

- [ ] **Step 5: Verify `build.rs` in dev mode, icon rendering, and `package-macos.sh` syntax/behavior**

Run:
1. `cargo test -p agent-desk-app` (verifies dev build with `OUT_DIR/Info.plist` succeeds).
2. `bash -n scripts/package-macos.sh` (verifies shell syntax).
3. `plutil -lint crates/app/assets/Info.plist packaging/macos/entitlements.plist` (verifies both plists are valid XML).
Expected: All 3 exit 0 with no errors. *(Full release `./scripts/package-macos.sh` smoke verification runs at the end of Task 6 so we only pay release compile cost once after updater code is in!)*

- [ ] **Step 6: Commit**

```bash
git add crates/app/assets/Info.plist crates/app/build.rs packaging/macos/ scripts/package-macos.sh .gitignore
git commit -m "feat(packaging): add macOS arm64 .app/.dmg/.zip bundler and unified Info.plist"
```

---

### Task 3: Core Updater Engine & `UpdateSettings` Persistence

**Files:**
- Modify: `crates/core/Cargo.toml`
- Modify: `crates/core/src/settings_store.rs`
- Create: `crates/core/src/updater.rs`
- Modify: `crates/core/src/lib.rs:1-45`

**Interfaces:**
- Consumes: `sha2` (workspace dep), `SettingsStore` (`get_kv` / `set_kv`), `CoreError`
- Produces (`agent_desk_core::updater`):
  - `pub const UPDATE_SETTINGS_KEY: &str = "app_update_settings_v1";`
  - `pub const MAX_MANIFEST_BYTES: usize = 256 * 1024;`
  - `pub const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;`
  - `pub const MAX_NOTES_BYTES: usize = 8 * 1024;`
  - `pub struct UpdateSettings { pub repo: String, pub auto_check: bool, pub dismissed_version: Option<String> }` (`Default`: `repo: ""`, `auto_check: true`, `dismissed_version: None`, `#[serde(rename_all = "camelCase")]`)
  - `pub struct SemVer { pub major: u64, pub minor: u64, pub patch: u64, pub prerelease: Option<String> }` (`Ord`, `parse(&str) -> Result<Self, UpdateError>`)
  - `pub struct UpdateManifest { pub schema: u32, pub version: String, pub tag: String, pub arch: String, pub published_at: Option<String>, pub notes: String, pub download_url: String, pub dmg_url: Option<String>, pub sha256: String, pub size_bytes: Option<u64> }`
  - `pub struct UpdateReleaseInfo { pub version: String, pub tag: String, pub published_at: Option<String>, pub notes: String, pub download_url: String, pub dmg_url: Option<String>, pub sha256: String, pub size_bytes: Option<u64> }`
  - `pub enum UpdateCheckResult { UpToDate { current: String, latest: String }, UpdateAvailable(UpdateReleaseInfo), Unconfigured }`
  - `pub enum ManualOnlyReason { NotRunningFromAppBundle, BundleDirectoryNotWritable { dir: PathBuf } }`
  - `pub enum InstallCapability { SelfUpdate { app_bundle_path: PathBuf }, ManualDownloadOnly { reason: ManualOnlyReason } }`
  - `pub struct StagedUpdate { pub version: String, pub staged_app_path: PathBuf, pub target_app_path: PathBuf, pub staging_root: PathBuf }`
  - `pub enum UpdateError { InvalidRepo(String), Network(String), InvalidManifest(String), ChecksumMismatch { expected: String, actual: String }, ExtractionFailed(String), InvalidBundle(String), NotSelfUpdatable(String), Io(String) }`
  - `pub trait UpdateHttpTransport: Send + Sync { fn fetch_text(&self, url: &str, timeout: Duration, max_bytes: usize) -> Result<String, UpdateError>; fn download_to_file(&self, url: &str, dest: &Path, timeout: Duration, max_bytes: u64, on_progress: &dyn Fn(u64, Option<u64>)) -> Result<u64, UpdateError>; }`
  - `pub struct UnavailableUpdateTransport;`
  - `pub fn validate_repo_slug(raw: &str) -> Result<String, UpdateError>`
  - `pub fn build_latest_manifest_url(repo: &str) -> Result<String, UpdateError>`
  - `pub fn validate_release_url(raw: &str, allow_loopback_http: bool) -> Result<String, UpdateError>`
  - `pub fn parse_and_validate_manifest(raw_json: &str, allow_loopback_http: bool) -> Result<UpdateManifest, UpdateError>`
  - `pub fn check_for_update(current_version: &str, repo: Option<&str>, transport: &dyn UpdateHttpTransport) -> Result<UpdateCheckResult, UpdateError>`
  - `pub fn detect_install_capability(current_exe: &Path) -> InstallCapability`
  - `pub fn verify_file_sha256(path: &Path, expected_hex: &str) -> Result<String, UpdateError>`
  - `pub fn cleanup_stale_staging_dirs(updates_root: &Path)`
  - `pub enum StagingProgress { Downloading { downloaded_bytes: u64, total_bytes: Option<u64> }, Verifying }`
  - `pub fn prepare_staged_update(release: &UpdateReleaseInfo, target_app_path: &Path, updates_root: &Path, transport: &dyn UpdateHttpTransport, on_progress: &dyn Fn(StagingProgress)) -> Result<StagedUpdate, UpdateError>`
  - `pub fn generate_apply_script(old_pid: u32, staged: &StagedUpdate, log_path: &Path, relaunch: bool) -> String`
  - `pub fn spawn_apply_and_relaunch_helper(old_pid: u32, staged: &StagedUpdate, updates_root: &Path) -> Result<PathBuf, UpdateError>`
- Produces (`agent_desk_core::settings_store::SettingsStore`):
  - `pub fn get_update_settings(&self) -> Result<crate::updater::UpdateSettings, CoreError>`
  - `pub fn set_update_settings(&self, settings: &crate::updater::UpdateSettings) -> Result<(), CoreError>`

- [ ] **Step 1: Add `sha2.workspace = true` to `crates/core/Cargo.toml` and write failing unit tests for `updater` & `settings_store`**

Add `sha2.workspace = true` to `crates/core/Cargo.toml`, export `pub mod updater;` in `crates/core/src/lib.rs`, and add failing tests in `crates/core/src/updater.rs` and `crates/core/src/settings_store.rs` covering Review Focus #2, #3, #4, #5:
- `semver_ordering_handles_v_prefix_and_prerelease`: `"v0.2.0" > "0.1.9"`, `"0.2.0" > "0.2.0-rc.1"`, `"0.2.0-beta.2" > "0.2.0-beta.1"`, rejects `"abc"` and `"1.2"`.
- `validate_repo_slug_and_manifest_url_reject_injection`: accepts `"owner/agent-desk"` → `"https://github.com/owner/agent-desk/releases/latest/download/latest.json"`; rejects `"../evil/repo"`, `"owner/repo/extra"`, `"owner/repo?x=1"`, `"owner/repo with space"`, `""`.
- `parse_manifest_rejects_bad_schema_arch_http_url_and_bad_sha`: rejects `schema: 2`, `arch: "x86_64"`, `downloadUrl: "http://evil.com/a.zip"`, `sha256: "short"`.
- `detect_install_capability_distinguishes_dev_writable_and_readonly`:
  - `/repo/target/debug/agent-desk` → `ManualDownloadOnly { reason: NotRunningFromAppBundle }`
  - `<tmp>/Agent Desk.app/Contents/MacOS/agent-desk` (writable `<tmp>`) → `SelfUpdate { app_bundle_path: <tmp>/Agent Desk.app }`
  - `<readonly_tmp>/Agent Desk.app/Contents/MacOS/agent-desk` (`0o555`) → `ManualDownloadOnly { reason: BundleDirectoryNotWritable { .. } }` (restore `0o755` before cleanup).
- `prepare_staged_update_verifies_sha_and_rejects_mismatch`: mock transport writes zip bytes; wrong SHA-256 returns `ChecksumMismatch` and deletes the downloaded `.zip`.
- `prepare_staged_update_extracts_valid_bundle_and_rejects_symlink_escape`: creates a real `.zip` via `ditto -c -k` containing a valid `Agent Desk.app/Contents/{Info.plist, MacOS/agent-desk}` (mode `0o755`) and verifies `prepare_staged_update` returns `Ok(StagedUpdate)`; then creates a `.zip` where `Contents/MacOS/agent-desk` is a symlink to `/bin/sh` (outside staging) and asserts `Err(UpdateError::InvalidBundle(_))`.
- `generate_apply_script_quotes_spaces_and_executes_atomic_swap_with_rollback`:
  - Verifies generated script single-quotes `/Applications/Agent Desk.app` safely, waits up to 20s on `$OLD_PID`, and rolls back `$BACKUP` if swap fails.
  - Executes the generated script with `relaunch = false` against a temp dir containing `"Agent Desk.app"` (v1) and staged `"Agent Desk.app"` (v2) with an already-exited PID, verifying v2 replaces v1 cleanly and backup is removed.
- `settings_store_update_settings_round_trip_and_corrupt_recovery`: saves/loads `UpdateSettings`, verifies corrupt JSON falls back to `UpdateSettings::default()`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p agent-desk-core updater && cargo test -p agent-desk-core update_settings`
Expected: FAIL.

- [ ] **Step 3: Implement `crates/core/src/updater.rs` and `SettingsStore` methods**

Implement `crates/core/src/updater.rs`:
- `SemVer::parse` + `Ord`: split optional `-prerelease`, parse `major.minor.patch` as `u64`; compare `major`, `minor`, `patch`, then `None > Some(_)` and dot-separated numeric/lexical prerelease identifiers per SemVer 2.0.0.
- `validate_repo_slug`: trim, split on `/`, require exactly 2 segments, each non-empty, not `.` or `..`, every char ASCII alphanumeric or `.` / `_` / `-`.
- `validate_release_url`: parse via `url::Url`, require `https` scheme (or `http` only when `allow_loopback_http && matches!(host, "127.0.0.1" | "localhost")`), reject embedded credentials or control chars.
- `verify_file_sha256`: stream 64 KiB chunks into `sha2::Sha256`, compare lowercase hex against normalized `expected_hex`.
- `prepare_staged_update`: clean stale staging dirs → download into `<updates_root>/staging-<version>-<pid>/update.zip` (forwarding `StagingProgress::Downloading`) → emit `StagingProgress::Verifying` → `verify_file_sha256` (remove zip on error) → run `/usr/bin/ditto -x -k <zip> <extracted_dir>` → locate exactly one `*.app` directory at top level of `<extracted_dir>` → check `Contents/Info.plist` (regular file, not symlink escaping staging) and `Contents/MacOS/agent-desk` (regular file, canonical path inside `<extracted_dir>`, mode `& 0o111 != 0`).
- `generate_apply_script`: emit POSIX `/bin/sh` script with `single_quote_sh` helper (`'` → `'\''`), 100×0.2s `kill -0` wait loop (abort exit 1 if still alive without modifying target), `mv "$TARGET" "$BACKUP"`, `mv "$STAGED" "$TARGET" || ditto "$STAGED" "$TARGET"`, rollback `mv "$BACKUP" "$TARGET"` on failure, cleanup `$BACKUP` & `$STAGING_ROOT`, optional `/usr/bin/open "$TARGET"` when `relaunch == true`.
- `spawn_apply_and_relaunch_helper`: write `apply-<pid>.sh` with mode `0o700`, spawn `/bin/sh <script>` detached (`process_group(0)`, `stdin(Stdio::null())`, stdout/stderr appended to `<updates_root>/last-update.log`).
- In `crates/core/src/settings_store.rs`: add `UPDATE_SETTINGS_KEY` and `get_update_settings` / `set_update_settings` mirroring `get_coding_agent_settings` / `set_coding_agent_settings`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p agent-desk-core updater && cargo test -p agent-desk-core update_settings`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/core/Cargo.toml crates/core/src/lib.rs crates/core/src/updater.rs crates/core/src/settings_store.rs
git commit -m "feat(core): add updater engine, SHA-256 verification, and atomic macOS bundle swap"
```

---

### Task 4: HTTPS Streaming Update Transport (`crates/server`)

**Files:**
- Create: `crates/server/src/update_bridge.rs`
- Modify: `crates/server/src/lib.rs:1-45`

**Interfaces:**
- Consumes: `agent_desk_core::updater::{UpdateError, UpdateHttpTransport}`
- Produces (`agent_desk_server`):
  - `pub use update_bridge::ReqwestUpdateTransport;`
  - `impl ReqwestUpdateTransport { pub fn new(app_version: &str) -> Result<Self, String> }`
  - `impl UpdateHttpTransport for ReqwestUpdateTransport`

- [ ] **Step 1: Write failing unit tests in `crates/server/src/update_bridge.rs`**

Add `pub mod update_bridge;` and `pub use update_bridge::ReqwestUpdateTransport;` to `crates/server/src/lib.rs`, and write failing tests in `crates/server/src/update_bridge.rs` covering Review Focus #2:
- `redirect_policy_allows_https_cross_origin_and_blocks_http_downgrade`: tests pure helper `validate_redirect_hop(previous_urls, next_url, allow_loopback_http)` — allows `https://github.com/...` → `https://objects.githubusercontent.com/...`, blocks `https://github.com/...` → `http://objects.githubusercontent.com/...`, blocks >10 hops.
- `fetch_text_enforces_max_bytes_and_returns_body`: non-blocking timeout-guarded mock `TcpListener` (per `AGENTS.md` §4!) returning a body larger than `max_bytes` → returns `Err(UpdateError::Network(_))`; valid body → `Ok(body)`.
- `download_to_file_streams_bytes_reports_progress_and_enforces_limit`: non-blocking timeout-guarded mock `TcpListener` serving a 128 KiB payload → verifies file bytes on disk match, progress callback reports `downloaded == 131072`, and rejects when `max_bytes < 131072` (removing partial file).

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p agent-desk-server update_bridge` *(if sandbox blocks localhost TCP, re-run with `BypassSandbox: true` per `AGENTS.md` §4)*
Expected: FAIL.

- [ ] **Step 3: Implement `crates/server/src/update_bridge.rs`**

Implement `ReqwestUpdateTransport` modeled on `ReqwestGitForgeTransport`:
- `Policy::custom` delegating to `validate_redirect_hop` (max 10 redirects; HTTPS-only in production, rejecting any `https` → `http` downgrade; loopback HTTP allowed only in `#[cfg(test)]` constructor `new_for_test`).
- `User-Agent: Agent-Desk/<app_version>` header, no auth headers.
- 1-worker Tokio runtime (`thread_name("agent-desk-updater-http")`).
- `fetch_text`: checks HTTP 2xx, reads chunks via `resp.chunk().await`, enforces `max_bytes`, converts UTF-8.
- `download_to_file`: writes to `<dest>.part` then renames to `<dest>` on success (removes `<dest>.part` on any error), enforces `max_bytes`, calls `on_progress(downloaded, content_length)` throttled to every 64 KiB or 100ms plus final byte count.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p agent-desk-server update_bridge`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/server/src/update_bridge.rs crates/server/src/lib.rs
git commit -m "feat(server): add ReqwestUpdateTransport with HTTPS redirect and streaming progress"
```

---

### Task 5: Pure Desktop Update State (`crates/app/src/update_state.rs`)

**Files:**
- Create: `crates/app/src/update_state.rs`
- Modify: `crates/app/src/main.rs:1-35`

**Interfaces:**
- Consumes: `agent_desk_core::updater::{InstallCapability, ManualOnlyReason, StagedUpdate, UpdateCheckResult, UpdateReleaseInfo, UpdateSettings}`
- Produces (`crate::update_state`):
  - `pub enum UpdateUiStatus { Idle, Checking { manual: bool }, UpToDate { checked_at_ms: i64 }, Available(UpdateReleaseInfo), Downloading { release: UpdateReleaseInfo, downloaded_bytes: u64, total_bytes: Option<u64> }, Verifying { release: UpdateReleaseInfo }, Applying { version: String }, Failed { message: String, release: Option<UpdateReleaseInfo> } }`
  - `pub enum UpdateBackgroundEvent { CheckFinished { manual: bool, checked_at_ms: i64, result: Result<UpdateCheckResult, String> }, DownloadProgress { downloaded_bytes: u64, total_bytes: Option<u64> }, Verifying, StagedReady { staged: StagedUpdate }, ActionFailed { message: String } }`
  - `pub struct AppUpdateState` with:
    - `pub fn new(current_version: String, settings: UpdateSettings, compile_time_repo: Option<String>, install_capability: InstallCapability) -> Self`
    - `pub fn effective_repo(&self) -> Option<String>`
    - `pub fn is_busy(&self) -> bool`
    - `pub fn should_show_sidebar_badge(&self) -> bool`
    - `pub fn should_show_update_banner(&self) -> bool`
    - `pub fn download_progress_fraction(&self) -> Option<f32>`
    - `pub fn format_progress_label(&self) -> Option<String>`
    - `pub fn begin_check(&mut self, manual: bool)`
    - `pub fn apply_check_result(&mut self, manual: bool, checked_at_ms: i64, result: Result<UpdateCheckResult, String>)`
    - `pub fn begin_download(&mut self, release: UpdateReleaseInfo)`
    - `pub fn update_download_progress(&mut self, downloaded_bytes: u64, total_bytes: Option<u64>)`
    - `pub fn mark_verifying(&mut self)`
    - `pub fn mark_applying(&mut self, version: String)`
    - `pub fn apply_action_error(&mut self, message: String)`
    - `pub fn dismiss_available_banner(&mut self) -> Option<String>`

- [ ] **Step 1: Declare `mod update_state;` in `crates/app/src/main.rs` and write failing unit tests in `crates/app/src/update_state.rs`**

Tests to include:
- `effective_repo_prefers_settings_over_compile_time_default`
- `auto_check_failure_stays_silent_while_manual_check_surfaces_error`
- `banner_visibility_respects_dismissed_version_but_reappears_for_newer_version`
- `sidebar_badge_stays_visible_even_when_banner_dismissed`
- `download_progress_fraction_and_label_format_mb_cleanly` (e.g. `14.2 / 28.4 MB (50%)` and indeterminate `14.2 MB` when `total_bytes == None`)
- `action_error_preserves_available_release_for_retry`

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p agent-desk-app update_state`
Expected: FAIL.

- [ ] **Step 3: Implement `crates/app/src/update_state.rs`**

Implement all types and pure state transitions with saturating/safe math (`f32::clamp(0.0, 1.0)`).

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p agent-desk-app update_state`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/update_state.rs crates/app/src/main.rs
git commit -m "feat(app): add pure AppUpdateState machine and unit tests"
```

---

### Task 6: Desktop GPUI Update UI, Background Lifecycle Wiring & Full Packaging Smoke Check

**Files:**
- Create: `crates/app/src/update_view.rs`
- Modify: `crates/app/src/main.rs:1-40`
- Modify: `crates/app/src/sidebar_view.rs:1968-2055`
- Modify: `crates/app/src/remote_access_view.rs:1695-1775`
- Modify: `crates/app/src/view.rs` (fields on `AgentDeskView`, constructor init, 3s auto-check task, `UpdateBackgroundEvent` channel poll, `render_update_banner` under `render_top_bar`, `update_repo_input` in `sync_all_input_themes`)

**Interfaces:**
- Consumes:
  - `agent_desk_core::updater::*` (Task 3)
  - `agent_desk_core::settings_store::SettingsStore::{get_update_settings, set_update_settings}` (Task 3)
  - `agent_desk_server::ReqwestUpdateTransport` (Task 4)
  - `crate::update_state::*` (Task 5)
- Produces: Complete end-to-end macOS app packaging + in-app update experience

- [ ] **Step 1: Add `mod update_view;` in `crates/app/src/main.rs` and create `crates/app/src/update_view.rs`**

Implement `impl AgentDeskView` methods in `crates/app/src/update_view.rs` (English copy, 100% `ThemeTokens`, Lucide SVG icons):
- `pub(crate) fn trigger_update_check(&mut self, manual: bool, cx: &mut Context<Self>)`:
  - Guards `if self.update_state.is_busy() { return; }`.
  - Resolves `effective_repo()`; if `None`, sets friendly status (`Unconfigured` on manual check; no-op on auto-check).
  - Spawns worker thread calling `agent_desk_core::updater::check_for_update(...)` via `Arc<dyn UpdateHttpTransport>` and sends `UpdateBackgroundEvent::CheckFinished` over `self.update_event_tx`.
- `pub(crate) fn trigger_update_install(&mut self, release: UpdateReleaseInfo, cx: &mut Context<Self>)`:
  - If `InstallCapability::ManualDownloadOnly` → opens `release.dmg_url.as_deref().unwrap_or(&release.download_url)` via `/usr/bin/open` after validating `https://`.
  - If `InstallCapability::SelfUpdate { app_bundle_path }` → marks `begin_download`, spawns worker thread calling `prepare_staged_update` (mapping `StagingProgress::Downloading` → `UpdateBackgroundEvent::DownloadProgress` and `StagingProgress::Verifying` → `UpdateBackgroundEvent::Verifying`) → on `Ok(staged)` sends `StagedReady { staged }`; on `Err(err)` sends `ActionFailed { message }`.
- `pub(crate) fn handle_update_background_event(&mut self, event: UpdateBackgroundEvent, cx: &mut Context<Self>)`:
  - Updates `self.update_state`; when `StagedReady { staged }` arrives, calls `spawn_apply_and_relaunch_helper(std::process::id(), &staged, &updates_root)` → on `Ok(_)` marks `Applying` and invokes `cx.quit()`; on `Err(err)` calls `apply_action_error(...)`.
- `pub(crate) fn save_update_repo_from_input(&mut self, cx: &mut Context<Self>)`: validates empty (clears override) or `validate_repo_slug`, persists via `SettingsStore::set_update_settings`, updates `self.update_state`.
- `pub(crate) fn toggle_auto_check_updates(&mut self, cx: &mut Context<Self>)` and `pub(crate) fn dismiss_update_banner(&mut self, cx: &mut Context<Self>)`: updates `UpdateSettings` and persists to `state.db`.
- `pub(crate) fn render_update_banner(&self, p: &ThemeTokens, cx: &mut Context<Self>) -> Option<Div>`: sleek hairline banner shown below `render_top_bar` when `should_show_update_banner()` is true (`"Agent Desk vX.Y.Z is available"`, **`Update & Restart`** / **`Download DMG`**, **`Details`**, **`×`**).
- `pub(crate) fn render_app_updates_section(&self, p: &ThemeTokens, cx: &mut Context<Self>) -> Div`: card in `Settings → General` matching `settings_card` style with current version (`v0.1.0`), install mode pill (`Installed App` vs `Manual Download Only`), auto-check toggle, `GitHub Releases Repository` input (`self.update_repo_input`) + `Save`, `Check for Updates` button (`IconName::RefreshCw`), release notes box, live progress bar, primary **`Update & Restart`** / **`Open Download`** button, and secondary **`Download DMG`** link.

- [ ] **Step 2: Wire `AgentDeskView`, `sidebar_view.rs`, and `remote_access_view.rs`**

- `crates/app/src/view.rs`:
  - Add fields: `pub(crate) update_state: crate::update_state::AppUpdateState`, `pub(crate) update_repo_input: Entity<ComposerInput>`, `pub(crate) update_repo_error: Option<String>`, `update_transport: Arc<dyn agent_desk_core::updater::UpdateHttpTransport>`, `update_event_tx: std::sync::mpsc::Sender<crate::update_state::UpdateBackgroundEvent>`.
  - Initialize in `AgentDeskView::new`: load `UpdateSettings` from `settings_store`, detect `InstallCapability` from `std::env::current_exe()`, build `ReqwestUpdateTransport::new(env!("CARGO_PKG_VERSION"))` (falling back to `UnavailableUpdateTransport` on error), initialize `update_repo_input` with `settings.repo` and placeholder `"owner/repo"`, start GPUI background poll task reading `update_event_rx` into `handle_update_background_event`, and spawn a 3-second delayed task calling `this.trigger_update_check(false, cx)` when `settings.auto_check` is true.
  - Register `&self.update_repo_input` inside `sync_all_input_themes`.
  - In `AgentDeskView::render`, right after `root = root.child(self.render_top_bar(p, cx));`, attach `if let Some(banner) = self.render_update_banner(p, cx) { root = root.child(banner); }`.
- `crates/app/src/sidebar_view.rs`: inside `render_sidebar_footer`, when `self.update_state.should_show_sidebar_badge()`, render a compact `IconName::Download` button with an accent dot before `shortcuts_button` that opens `SettingsTab::General`.
- `crates/app/src/remote_access_view.rs`: at the end of `append_general_tab`, append `self.render_app_updates_section(p, cx)`.

- [ ] **Step 3: Run all mandatory Cargo verification gates**

Run (with `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` if `xcode-select` points to `CommandLineTools`, and `BypassSandbox: true` if sandbox blocks localhost TCP / xcode_select_link):
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --bin agent-desk
```
Expected: 0 errors, 0 warnings, all tests green.

- [ ] **Step 4: Run end-to-end macOS packaging smoke test**

Run:
```bash
./scripts/package-macos.sh --repo example/agent-desk-releases
```
Verify:
1. `codesign --verify --deep --strict "dist/Agent Desk.app"` exits 0.
2. `/usr/libexec/PlistBuddy -c "Print :CFBundleIdentifier" "dist/Agent Desk.app/Contents/Info.plist"` prints `com.agentdesk.desktop`, `CFBundleShortVersionString` matches `Cargo.toml`, and `NSMicrophoneUsageDescription` / `NSSpeechRecognitionUsageDescription` / `NSLocalNetworkUsageDescription` are present.
3. `otool -l "dist/Agent Desk.app/Contents/MacOS/agent-desk" | grep -c __info_plist` prints `0` (no duplicate stale plist embedded inside `.app` binary).
4. `dist/Agent Desk.app/Contents/Resources/AppIcon.icns` exists and is non-empty.
5. `shasum -a 256 "dist/Agent-Desk-0.1.0-arm64.zip"` matches `sha256` in `dist/latest.json`, and `stat -f%z` matches `sizeBytes`.
6. `hdiutil verify "dist/Agent-Desk-0.1.0-arm64.dmg"` exits 0 (and mounting verifies `Agent Desk.app`, `Applications` symlink, and `README-First-Launch.txt`).

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/update_view.rs crates/app/src/main.rs crates/app/src/sidebar_view.rs crates/app/src/remote_access_view.rs crates/app/src/view.rs
git commit -m "feat(app): wire Desktop GPUI update banner, Settings card, and self-update flow"
```
