# Stage 5D-2 Desktop Native STT (`Speech.framework` + TCC `Info.plist`) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Enable full two-way native Voice input (STT + live interim transcript + hands-free approval/question commands + `auto_listen` + `autoSend`) across Desktop GPUI on macOS 13.7+ with zero new Cargo dependencies and a single `agent-desk` binary.

**Architecture:** Compile a compact Objective-C ARC bridge (`crates/core/src/voice/macos_stt.m`) into a static library via `crates/core/build.rs` using Xcode's `clang`, wrap it behind `MacOsSpeechSttBackend` implementing an expanded `DesktopSttBackend` trait, and wire it into `DesktopVoiceRuntime::with_stt`. Embed `crates/app/assets/Info.plist` into `__TEXT,__info_plist` of the `agent-desk` binary via `crates/app/build.rs`, then build GPU-free `voice_dispatch.rs` + STT state/echo-guard helpers in `voice_state.rs` and connect all Desktop surfaces (Composer for Chat/Split/New Session, Subagent footer, `VoiceStatusStrip`, `SettingsTab::Voice`, `ActiveModal::VoiceSettings`, Spotlight `Cmd+K`, and `Escape`).

**Tech Stack:** Rust Edition 2024, GPUI `0.2.2`, macOS `Speech.framework` (`SFSpeechRecognizer`) + `AVFoundation.framework` (`AVAudioEngine`) + `Foundation.framework`, Objective-C ARC via `clang` / `ar`.

**Spec:** [docs/superpowers/specs/2026-12-21-stage5d2-desktop-native-stt-design.md](../specs/2026-12-21-stage5d2-desktop-native-stt-design.md)

## Global Constraints

- **0 new dependencies:** `Cargo.toml`, `Cargo.lock`, `crates/core/Cargo.toml`, `crates/server/Cargo.toml`, `crates/app/Cargo.toml`, `web/package.json`, `web/package-lock.json` MUST remain completely untouched.
- **1 binary (`agent-desk`):** No external helper executables or orphan child processes.
- **No changes to `crates/server` or `web/`**.
- **Crate boundary (`AGENTS.md` §2):** `crates/core` MUST remain free of `gpui` / HTTP frameworks.
- **macOS TCC & non-macOS safety:** Embed `NSMicrophoneUsageDescription` and `NSSpeechRecognitionUsageDescription` in `__TEXT,__info_plist` for binary `agent-desk` only (`#[cfg(target_os = "macos")]` / `CARGO_CFG_TARGET_OS == "macos"`); other OS targets fall back cleanly to `NoopSttBackend`.
- **No `.unwrap()` / `.expect()` in production code**; safe arithmetic (`saturating_*` / `checked_*`); wrap ObjC `AVAudioEngine` setup in `@try / @catch`; synchronize `ad_stt_destroy` with `dispatch_sync` before freeing Rust `Arc::from_raw`.
- **UI copy:** Desktop GPUI labels in **English** (matching UI Parts 1–5 & Settings Go-parity); spoken TTS confirmations remain bilingual (`vi-VN` / `en-US`) matching `settings.lang`.
- **Hardware-free unit tests:** All `cargo test` runs use `NoopSttBackend` or mock `FakeSttBackend`, never opening real microphones.
- **New Session safety:** On Desktop, `self.state.new_session_draft.is_some()` shares the main Composer — when listening starts while `new_session_draft.is_some()`, tag origin as `VoiceSttOrigin::NewSession`, which strictly calls `append_transcript_to_prompt` and NEVER executes permission commands or auto-submits.

## Review Focus

1. **Double-final or late callback after `stop()` / barge-in:** rapid double-click on Mic or TTS preemption must drop stale callbacks using `generation: u64` and `finalDelivered` flag, emitting at most one `SttFinal` per generation.
2. **Echo loop & stale `auto_listen` timer:** `SpeechFinished { completed: true }` arms a 400ms timer, but switching session/split pane, cancelling `new_session_draft`, toggling Voice off, clicking Mic/Stop, or receiving new TTS must invalidate `auto_listen_timer_seq` so mic never re-opens unexpectedly.
3. **Destruction race on `MacOsSpeechSttBackend::drop`:** `ad_stt_destroy` must finish pending callbacks on the serial dispatch queue before `Arc::from_raw(ctx)` drops Rust state, and must never deadlock if called outside the callback queue.
4. **No microphone / 0 Hz `AVAudioEngine` input format:** must return `SttError` via `@try/@catch` and format check instead of crashing the app.
5. **Multiple pending permissions/questions:** `inline_permissions.len() > 1` must emit `MULTI_PERMISSION_VOICE_HINT` and never approve/deny/answer by voice.

---

### Task 1: Core — Objective-C `Speech.framework` Bridge (`build.rs`, `macos_stt.m`, `macos_stt.rs`)

**Files:**
- Create: `crates/core/build.rs`
- Create: `crates/core/src/voice/macos_stt.m`
- Create: `crates/core/src/voice/macos_stt.rs`
- Modify: `crates/core/src/voice/mod.rs` (export `pub mod macos_stt;` or re-export `default_desktop_stt_backend`)
- Modify: `crates/core/src/voice/engine.rs` (define `SttPermissionStatus`, `SttEvent`, `SttEventSink`, and expanded `DesktopSttBackend` + `NoopSttBackend` — keep `DesktopVoiceRuntime` compile-clean alongside Task 2, or fold Task 1 & 2's minimal trait compile together)

**Interfaces:**
- `SttPermissionStatus`: `NotDetermined | Authorized | MicDenied | SpeechDenied | Restricted | Unavailable` (mapping codes `0..=5` from ObjC).
- `SttEvent`: `PermissionUpdated(SttPermissionStatus) | ListeningChanged(bool) | Interim { generation, text } | Final { generation, text } | Error { generation, message }`.
- `SttEventSink = Arc<dyn Fn(SttEvent) + Send + Sync>`.
- `DesktopSttBackend`: `is_supported`, `permission_status`, `set_event_sink`, `request_permissions`, `start(generation, lang)`, `stop(discard_result)`.
- `default_desktop_stt_backend() -> Arc<dyn DesktopSttBackend>`.
- C ABI: `ad_stt_create`, `ad_stt_destroy`, `ad_stt_permission_status`, `ad_stt_request_permissions`, `ad_stt_start`, `ad_stt_stop(handle, generation, discard_result)`.

- [ ] **Step 1:** Update `crates/core/src/voice/engine.rs` with `SttPermissionStatus`, `SttEvent`, `SttEventSink`, expanded `DesktopSttBackend`, and `NoopSttBackend`.
- [ ] **Step 2:** Create `crates/core/build.rs` (macOS-only `clang -c -fobjc-arc -Wall -Wextra -Werror -O2 -mmacosx-version-min=12.0` + `ar rcs libagent_desk_macos_stt.a` + framework links `Speech`, `AVFoundation`, `Foundation`). Respect `CC` / `xcrun --find clang` and `xcrun --show-sdk-path`.
- [ ] **Step 3:** Create `crates/core/src/voice/macos_stt.m` (serial `dispatch_queue_t`, `activeGeneration`, `finalDelivered`, `lastTranscript`, `requiresOnDeviceRecognition` guarded by `recognizer.supportsOnDeviceRecognition`, `@try/@catch` + `sampleRate > 0 && channelCount > 0` check, `discard_result` handling on `ad_stt_stop`, `dispatch_sync` teardown in `ad_stt_destroy`, async `AVCaptureDevice` + `SFSpeechRecognizer` permission flow).
- [ ] **Step 4:** Create `crates/core/src/voice/macos_stt.rs` wrapping the C ABI safely (`catch_unwind` in `extern "C"` trampoline, `CStr::from_ptr`, `Drop` calling `ad_stt_destroy` then `Arc::from_raw`, non-macOS fallback returning `NoopSttBackend`) and export from `crates/core/src/voice/mod.rs`. Add unit tests for `permission_code_to_status` and `locale_tag_for_lang` + safe `NoopSttBackend` behavior.
- [ ] **Step 5:** Verify `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check && cargo clippy -p agent-desk-core --all-targets -- -D warnings && cargo test -p agent-desk-core voice::` (confirm ObjC builds cleanly with `-Wall -Wextra -Werror`).
- [ ] **Step 6:** Commit `feat(core): add native macOS Speech.framework STT bridge`.

---

### Task 2: Core — `DesktopVoiceRuntime::with_stt`, Barge-In & Echo Prevention

**Files:**
- Modify: `crates/core/src/voice/engine.rs`

**Interfaces:**
- Add `VoiceRuntimeEvent` variants: `SttPermission(SttPermissionStatus)`, `SttStarted { generation: u64 }`, `SttInterim { generation: u64, text: String }`, `SttFinal { generation: u64, text: String }`, `SttStopped { generation: u64 }`, `SttError { generation: u64, message: String }`.
- Keep `DesktopVoiceRuntime::new(tts_backend)` calling `Self::with_stt(tts_backend, Arc::new(NoopSttBackend))`.
- Add `DesktopVoiceRuntime::with_stt(tts_backend, stt_backend)` + methods: `stt_supported`, `stt_permission_status`, `request_stt_permissions`, `start_listening(lang) -> Result<u64, String>`, `stop_listening(discard_result: bool)`.
- Barge-in: `start_listening` calls `self.stop_speaking()` before `stt_backend.start(gen, lang)`.
- Echo prevention: `enqueue` calls `self.stt_backend.stop(true)` before enqueueing TTS.
- `Drop` calls `self.stt_backend.stop(true)`.

- [ ] **Step 1 (RED):** Write failing unit tests in `crates/core/src/voice/engine.rs` using `FakeTtsBackend` + `FakeSttBackend`:
  - `runtime_stt_barge_in_stops_tts_before_starting_stt_and_increments_generation`
  - `runtime_tts_enqueue_stops_active_stt_with_discard_for_echo_prevention`
  - `runtime_stt_forwards_events_handles_start_error_and_stops_on_drop`
- [ ] **Step 2:** Run `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-core voice::engine::tests::runtime_stt` and confirm RED.
- [ ] **Step 3 (GREEN):** Implement `DesktopVoiceRuntime::with_stt` and STT methods cleanly without holding mutexes across backend calls.
- [ ] **Step 4:** Re-run `cargo fmt --all -- --check`, `cargo clippy -p agent-desk-core --all-targets -- -D warnings`, `cargo test -p agent-desk-core voice::`.
- [ ] **Step 5:** Commit `feat(core): wire DesktopSttBackend into DesktopVoiceRuntime with barge-in and echo guard`.

---

### Task 3: App — Embed TCC `Info.plist` into `agent-desk` Binary

**Files:**
- Create: `crates/app/assets/Info.plist`
- Create: `crates/app/build.rs`

- [ ] **Step 1:** Create `crates/app/assets/Info.plist` with `CFBundleIdentifier` (`com.agentdesk.desktop`), `CFBundleName` (`Agent Desk`), `CFBundleDisplayName`, `CFBundlePackageType` (`APPL`), `CFBundleShortVersionString` (`0.1.0`), `CFBundleVersion` (`1`), `NSMicrophoneUsageDescription`, and `NSSpeechRecognitionUsageDescription`.
- [ ] **Step 2:** Create `crates/app/build.rs` emitting `cargo:rustc-link-arg-bin=agent-desk=-Wl,-sectcreate,__TEXT,__info_plist,<abs_path>` only when `CARGO_CFG_TARGET_OS == "macos"` (with `cargo:rerun-if-changed`).
- [ ] **Step 3:** Build `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk` and verify with `otool -s __TEXT __info_plist target/debug/agent-desk` (or `strings` / python plist extraction) that `NSMicrophoneUsageDescription` and `NSSpeechRecognitionUsageDescription` are embedded inside `target/debug/agent-desk`.
- [ ] **Step 4:** Commit `chore(app): embed macOS TCC Info.plist for mic and speech recognition`.

---

### Task 4: App — Pure `voice_dispatch.rs`, `voice_state.rs` STT Machine & Spotlight Action

**Files:**
- Create: `crates/app/src/voice_dispatch.rs`
- Modify: `crates/app/src/voice_state.rs`
- Modify: `crates/app/src/main.rs` (`mod voice_dispatch;`)
- Modify: `crates/app/src/state.rs` (add `SpotlightActionKind::ToggleVoiceListening` + Spotlight entry `"Voice: Start / Stop Listening"` + update tests)

**Interfaces:**
- `voice_state.rs`: `VoiceSttOrigin` (`Chat | Subagent | NewSession`), STT fields on `DesktopVoiceState` (`stt_supported`, `stt_permission`, `listening`, `listening_generation`, `interim_transcript`, `auto_listen_armed`, `auto_listen_timer_seq`, `stt_origin`, `pending_start_origin`), pure helpers (`begin_listening`, `update_interim`, `finish_listening`, `arm_auto_listen_for_next_tts`, `consume_auto_listen_on_tts_finished`, `cancel_pending_auto_listen`, `should_auto_listen_after_completion`, `stt_status_label`, `stt_permission_help_text`).
- `voice_dispatch.rs`: `MULTI_PERMISSION_VOICE_HINT`, `append_transcript_to_prompt`, `DesktopVoiceAction`, `plan_voice_transcript_dispatch` (1-to-1 with `web/src/lib/voiceDispatch.ts`, plus `is_new_session: bool` forcing `DictatePrompt { text, auto_send: false }` and English UI hint strings).

- [ ] **Step 1 (RED):** Write failing unit tests in `crates/app/src/voice_dispatch.rs` and `crates/app/src/voice_state.rs` covering:
  - all command branches (`stop_speaking`, `replay`, `ambiguous_permission`, `approve`, `deny`, `select_option` single+`auto_send`, multi-select/`!auto_send` setting `auto_listen_after`, last step submit, `custom_answer`, `submit_question`, `dictate_prompt`),
  - `NewSession` ignoring commands and `auto_send`,
  - `voice_commands = false` dictating or hinting when dictation disallowed,
  - `DesktopVoiceState` generation filtering, `auto_listen` 400ms arm/consume/cancel invalidation, target-change cancellation, and TCC status labels.
- [ ] **Step 2:** Run `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app voice_` and confirm RED.
- [ ] **Step 3 (GREEN):** Implement `voice_dispatch.rs`, extend `voice_state.rs`, declare `mod voice_dispatch;` in `main.rs`, add `SpotlightActionKind::ToggleVoiceListening` in `state.rs` (and minimal exhaustive arms in `view.rs` so `cargo test -p agent-desk-app` compiles cleanly).
- [ ] **Step 4:** Run `cargo fmt --all -- --check`, `cargo clippy -p agent-desk-app --all-targets -- -D warnings`, `cargo test -p agent-desk-app voice_`.
- [ ] **Step 5:** Commit `feat(app): add pure voice_dispatch, STT state machine, and Spotlight listening action`.

---

### Task 5: App — Wire Native Mic, `VoiceStatusStrip`, Settings TCC Status, Echo-Guard & Verification

**Files:**
- Modify: `crates/app/src/voice_view.rs`
- Modify: `crates/app/src/remote_access_view.rs` (`append_voice_tab`)
- Modify: `crates/app/src/chat_view.rs` (Subagent footer Mic button)
- Modify: `crates/app/src/view.rs` (init `DesktopVoiceRuntime::with_stt(..., default_desktop_stt_backend())`, Composer Mic button for Chat/Split/NewSession, `handle_cancel_new_session_draft` stop listening, `Escape` cancels listening without breaking IME, `SpotlightActionKind::ToggleVoiceListening` handler, 400ms `auto_listen` timer, `dispatch_voice_actions` wiring `decide_permission` / `question_wizard` / `composer`)
- Modify: `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md` & `README.md` (mark Stage 5D-2 complete and sync README status cleanly)

- [ ] **Step 1:** Wire `DesktopVoiceRuntime::with_stt(Arc::new(MacOsSayBackend::new()), default_desktop_stt_backend())` in `view.rs`; initialize `stt_supported` and `stt_permission`.
- [ ] **Step 2:** Handle `VoiceRuntimeEvent::Stt*` + `SpeechFinished { completed: true }` 400ms echo-guard timer in `voice_view.rs` (`pending_start_origin` auto-starts after user clicks Allow on TCC dialog). Stop listening on target change, Voice off, or cancelling `new_session_draft`.
- [ ] **Step 3:** Implement `render_voice_mic_button` & upgrade `render_voice_status_strip` (`Listening...` + `interim_transcript` + `Stop` finalizing via `stop_listening(false)`), wire into:
  - Chat Composer (covering single-pane Chat, Split Pane focused Session, and New Session draft via `VoiceSttOrigin::NewSession`),
  - Subagent footer (when `enabled && stt_supported && (subagent_perms.len() == 1 || speaking || listening)`),
  - `SettingsTab::Voice` (`remote_access_view.rs`) & `ActiveModal::VoiceSettings` (`voice_view.rs`): replace `"arrives in Stage 5D-2"` banner with live TCC status + `Request Permission` / `Recheck` button + System Settings hint when denied,
  - `Escape` handler in `view.rs` (cancel listening with `stop_listening(true)` when `!focused_composing` and no modal/lightbox/popup owns Escape),
  - `SpotlightActionKind::ToggleVoiceListening`.
- [ ] **Step 4:** Remove any unused-code warnings, sync `2026-12-04-workspace-init-and-roadmap-design.md` and `README.md` (marking 5D-2 complete and syncing 5D-1/UI status concisely).
- [ ] **Step 5:** Run ALL fresh verification gates:
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check`
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings`
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace` *(sandboxed first; `BypassSandbox: true` if sandbox blocks the 7 localhost TCP socket tests)*
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk`
  - Confirm `otool -s __TEXT __info_plist target/debug/agent-desk` includes both TCC usage strings.
  - Confirm `git diff --stat main..HEAD -- Cargo.toml Cargo.lock crates/core/Cargo.toml crates/server/Cargo.toml crates/app/Cargo.toml web/package.json web/package-lock.json` is empty.
- [ ] **Step 6:** Commit `feat(app): wire native macOS Voice STT, Mic buttons, status strip, and TCC status`.
