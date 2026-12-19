# Kế hoạch Triển khai Chặng 5D-1 — Điều khiển giọng nói (Voice): Mobile PWA đầy đủ & Desktop TTS

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

- **Nhánh Git:** `feat/stage5d1-voice-mobile-and-desktop-tts` *(tạo nhánh trước khi bắt đầu Task 1; chỉ merge vào `main` sau khi toàn bộ cổng kiểm tra đều xanh)*
- **Goal:** Xây dựng trọn vẹn Voice 2 chiều (TTS + STT + lệnh thoại + tối ưu iOS Safari PWA) cho Mobile PWA (`web/`), lõi Voice thuần + lưu trữ `state.db` + backend `/usr/bin/say` trong `crates/core/src/voice/`, và toàn bộ giao diện Voice + tự đọc TTS tôn trọng Split Panes trong Desktop GPUI (`crates/app`), đồng thời giữ sẵn ranh giới trait `DesktopSttBackend` cho nhịp 5D-2.
- **Architecture:** Dual Native không phụ thuộc ngoài — Mobile PWA dùng Web Speech API thuần (`SpeechRecognition` + `speechSynthesis`) nối sự kiện WebSocket realtime và diff `loadState()`, cài đặt lưu riêng trên `localStorage`; Desktop GPUI dùng lõi thuần Rust (`crates/core/src/voice/`) + worker thread chạy `/usr/bin/say -f -` sau trait `DesktopTtsBackend` và state thuần `DesktopVoiceState`, cài đặt lưu riêng trong `~/.agent-desk/state.db`.
- **Tech Stack:** Rust Edition 2024, GPUI `0.2.2`, `rusqlite` (`SettingsStore`), macOS `/usr/bin/say`, React 19 + TypeScript 5.7 + Vite 6 (`web/`), `node --experimental-strip-types --test` (Node 24).
- **Spec:** `docs/superpowers/specs/2026-12-19-stage5d1-voice-mobile-and-desktop-tts-design.md`

## Global Constraints

- **0 dependency mới** trong `Cargo.toml` và `web/package.json`.
- **0 endpoint HTTP/WebSocket mới** trong `crates/server` (chỉ tự động nhúng lại `web/dist/` qua `rust-embed`).
- **Ranh giới crate:** `crates/core` cấm phụ thuộc `gpui` hay HTTP framework; không ghi vào `~/.agent-manager/hub.db` và không chỉnh sửa `../agent-manager`.
- **Ngôn ngữ & bản sao:** Giao diện ứng dụng giữ Tiếng Việt; lời đọc hỗ trợ song ngữ `vi-VN` (mặc định) và `en-US`; banner HTTP trên Mobile nhắc bật HTTPS (ngrok/Tailscale) qua cài đặt Truy cập từ xa của Agent Desk (không nhắc `./run.sh tailscale-https`).
- **Lưu trữ theo thiết bị:** Mobile PWA dùng `localStorage` key `agent_desk_voice_settings_v1` (fallback đọc một chiều từ `agent_manager_voice_settings_v1`); Desktop dùng `state.db` (`setting` bucket, key `voice_settings_v1`).
- **Schema `VoiceSettings` 11 trường JSON camelCase:** `enabled` (`false`), `autoSpeak` (`true`), `completionVerbosity` (`"short"`), `announceScope` (`"all_sessions"`), `inputMode` (`"tap_to_talk"`), `autoSend` (`false`), `voiceCommands` (`true`), `lang` (`"vi-VN"`), `voiceURI` (`""`), `rate` (`1.05`, kẹp `[0.8, 1.5]`, bước `0.05`, macOS `say -r` = `round(175.0 * rate)` → `140..=263` WPM), `keepScreenAwake` (`true`, chỉ điều khiển PWA Wake Lock, không đụng `caffeinate` Desktop).
- **An toàn Rust & TS:** Không dùng `unwrap()`/`expect()` trong code sản phẩm; dùng `saturating_*`/`checked_*`; mọi import nội bộ trong `web/src/lib/*.ts` dùng đuôi `.ts` để chạy trực tiếp `node --experimental-strip-types --test`.
- **macOS build note:** Nếu `xcode-select` trỏ vào CommandLineTools, chạy lệnh `cargo` kèm `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer`.

## Review Focus

1. **Cross-source double-speak & cancelled-turn false announcement:** Khi `turnCompleted { cancelled: true | false }` về qua realtime rồi `loadState()` / `replace_snapshot_with_meta` về ngay sau đó với `updatedAt` server khác và trạng thái chuyển `running -> idle`, hệ thống không được đọc 2 lần và tuyệt đối không được đọc lượt đã bấm Dừng (`cancelled: true`). *(Kiểm chứng ở Task 4 & Task 7)*
2. **macOS `say` embedded command injection & novelty-voice default:** Nội dung agent chứa `[[rate 400]]` / `[[slnc 1000]]` hoặc bắt đầu bằng `-v` không được điều khiển `/usr/bin/say`, và khi `voiceURI == ""` cho `en-US`, bộ chọn giọng không được rơi vào `Albert` hay `Bad News` vốn đứng đầu bảng chữ cái của `say -v '?'`. *(Kiểm chứng ở Task 1 & Task 2)*
3. **Desktop Split Workspace `Subagent` focused pane target misrouting:** Khi pane đang focus là `SplitLeafTarget::Subagent { parent_session_id, subagent_id }` (trong khi `chat_view_mode` vẫn là `Chat`), active target phải giải mã đúng là `VoiceTarget::Subagent` (không gộp về phiên cha), và đổi/cycle focus sang pane khác ở chế độ `ActiveChat` phải dừng câu đang đọc dở. *(Kiểm chứng ở Task 7)*
4. **iOS Safari missing `onend` stall, echo loop & barge-in race:** Chunk bị mất `onend` phải tự thoát nhờ watchdog và vô hiệu hóa token để sự kiện `onend` trễ không làm nhảy 2 chunk; `enqueueSpeech` phải hủy STT đang chạy và `startListening` phải hủy TTS đang chạy. *(Kiểm chứng ở Task 3)*
5. **Multi-permission ambiguity & casual sentence false approval:** Khi `inlinePermissions.length > 1`, lệnh `"duyệt"` / `"1"` phải trả `ambiguous_permission` và không bao giờ duyệt nhầm; câu dài `> 4` từ chứa `"ok"` hoặc `"duyệt"` phải rơi về `dictate_prompt` thay vì duyệt lệnh. *(Kiểm chứng ở Task 1 & Task 3)*

---

## Bản đồ file

- **`crates/core/src/voice/`:** `mod.rs` (exports), `settings.rs` (schema + chuẩn hóa + quy đổi WPM), `sanitizer.rs` (lọc markdown, khử `[[`/`]]`, chia chunk, template song ngữ), `commands.rs` (parser lệnh thoại thuần Rust), `engine.rs` (trait TTS/STT, `NoopSttBackend`, `MacOsSayBackend`, `DesktopVoiceRuntime`).
- **`crates/core/src/settings_store.rs` & `lib.rs`:** `pub mod voice;`, `load_voice_settings`, `save_voice_settings`.
- **`web/src/lib/`:** `voiceSettings.ts`, `voiceSanitizer.ts`, `voiceCommands.ts`, `voiceEngine.ts`, `voiceDispatch.ts`, `voiceEvents.ts`, `useVoiceRuntime.tsx`.
- **`web/tests/`:** `voiceSettings.test.ts`, `voiceSanitizer.test.ts`, `voiceCommands.test.ts`, `voiceEngine.test.ts`, `voiceDispatch.test.ts`, `voiceEvents.test.ts`.
- **`web/src/components/` & `web/src/App.tsx` & `web/src/styles.css`:** `VoiceSettingsPanel.tsx`, `VoiceSettingsModal.tsx`, `VoiceStatusStrip.tsx`, tích hợp vào `App.tsx`, `SessionDetail.tsx`, `SubagentDetail.tsx`, `NewSessionSheet.tsx`, `SettingsSheet.tsx`.
- **`crates/app/src/`:** `voice_state.rs` (state thuần + split-pane target resolver), `voice_view.rs` (modal, strip, controls, loa tin nhắn, runtime handlers), nối vào `main.rs`, `state.rs`, `view.rs`, `desktop_ux_view.rs`.

---

### Task 1: Core Voice Settings, Sanitizer, Bilingual Templates, Commands & `SettingsStore` Persistence (`crates/core`)

**Files:**
- Create: `crates/core/src/voice/mod.rs`
- Create: `crates/core/src/voice/settings.rs`
- Create: `crates/core/src/voice/sanitizer.rs`
- Create: `crates/core/src/voice/commands.rs`
- Modify: `crates/core/src/lib.rs` (thêm `pub mod voice;`)
- Modify: `crates/core/src/settings_store.rs` (thêm `VOICE_SETTINGS_KEY = "voice_settings_v1"`, `load_voice_settings`, `save_voice_settings`)

**Interfaces:**
- Consumes: `crate::questions::{is_ask_tool, parse_ask_question_items_from_json, split_recommended_option}`, `crate::models::CoreError`, `crate::acp::PendingPermissionInfo`, `crate::spotlight::normalize_search_text`, `SettingsStore::{get_kv, set_kv}`.
- Produces:
  - `voice::settings`: `VoiceLang` (`ViVn`, `EnUs`), `VoiceInputMode` (`TapToTalk`, `AutoListen`), `VoiceAnnounceScope` (`ActiveChat`, `AllSessions`), `VoiceCompletionVerbosity` (`Short`, `Brief`, `Full`), `VoiceSettings`, `VoiceSettingsPatch`, `VoiceSettings::normalize(&self) -> Self`, `VoiceSettings::apply_patch(&self, patch: &VoiceSettingsPatch) -> Self`, `rate_to_macos_wpm(rate: f32) -> u16`.
  - `voice::sanitizer`: `VoiceConfirmationKind` (`Approved`, `Denied`, `SelectedOption`, `CustomAnswer`, `Submitted`), `format_project_name_for_speech(project_name: &str) -> String`, `sanitize_for_speech(markdown: &str, max_chars: Option<usize>, lang: VoiceLang, append_more_cue: bool) -> String`, `sanitize_for_macos_say(text: &str) -> String`, `split_speech_chunks(text: &str, max_chunk_chars: usize) -> Vec<String>`, `build_completion_announcement(project_name: &str, summary: &str, last_assistant_text: Option<&str>, lang: VoiceLang, verbosity: VoiceCompletionVerbosity) -> String`, `build_completion_count_announcement(count: usize, lang: VoiceLang, project_names: &[String]) -> String`, `build_permission_announcement(perm: &PendingPermissionInfo, step_index: usize, project_name: &str, lang: VoiceLang) -> String`, `build_error_announcement(summary: &str, project_name: &str, lang: VoiceLang) -> String`, `build_command_confirmation(kind: VoiceConfirmationKind, lang: VoiceLang, option_number: Option<usize>, wait_for_confirm: bool) -> String`, `test_voice_sample(lang: VoiceLang) -> &'static str`.
  - `voice::commands`: `VoiceCommandResult` (`StopSpeaking`, `Replay`, `ApprovePermission { permission_id }`, `DenyPermission { permission_id }`, `SelectOption { permission_id, option_index }`, `SubmitQuestion { permission_id }`, `CustomAnswer { permission_id, text }`, `AmbiguousPermission { text }`, `DictatePrompt { text }`), `parse_voice_command(transcript: &str, inline_permissions: &[PendingPermissionInfo], question_step_index: usize) -> VoiceCommandResult`.
  - `SettingsStore`: `load_voice_settings(&self) -> Result<VoiceSettings, CoreError>`, `save_voice_settings(&self, settings: &VoiceSettings) -> Result<(), CoreError>`.

- [ ] **Step 1: Viết các unit test thất bại (RED)**
  - `voice::settings::tests`: mặc định (`ViVn`, `1.05`, `Short`, `AllSessions`, `TapToTalk`, `enabled: false`, `auto_speak: true`, `auto_send: false`, `voice_commands: true`, `keep_screen_awake: true`, `voice_uri: ""`); `normalize` kẹp `0.1 -> 0.8`, `9.0 -> 1.5`, `f32::NAN -> 1.05`, làm tròn 2 chữ số (`1.126 -> 1.13`); `apply_patch`; `rate_to_macos_wpm` (`0.8 -> 140`, `1.05 -> 184`, `1.5 -> 263`); serde JSON camelCase round-trip đúng tên khóa spec.
  - `settings_store::tests::voice_settings_default_save_load_and_corrupt_json_fallback`: thiếu key trả `VoiceSettings::default()`; lưu bản chưa kẹp sẽ được đọc lại đã chuẩn hóa; ghi JSON hỏng vào `("setting", "voice_settings_v1")` vẫn trả về `VoiceSettings::default()`.
  - `voice::sanitizer::tests`: xóa fenced code (```` ``` ```` / `~~~`) + fallback khi chỉ có code (`vi-VN` & `en-US`); bỏ bảng markdown, horizontal rules, thẻ HTML, URL `http(s)://`; đổi link/ảnh sang label; rút gọn đường dẫn dài về basename nhưng giữ `snake_case`; cắt theo ranh giới câu có/không kèm `moreDetailsCue`; **`sanitize_for_macos_say` khử `"[[rate 400]] xin chào [[slnc 1000]]"` và chuỗi bắt đầu bằng `"-v"`** *(Review Focus #2)*; `split_speech_chunks` trả từng đoạn `<= 180`; `build_completion_announcement` cho `Short` / `Brief` (~160, không cue) / `Full` (~450, có cue) kèm tên dự án; `build_completion_count_announcement` cho 1, 2, 3+ dự án khác nhau (bỏ qua tên chung `"Project"`); `build_permission_announcement` cho `ask_question` (>4 phương án) và duyệt lệnh thường; `build_error_announcement`; `build_command_confirmation`.
  - `voice::commands::tests`: toàn cục `StopSpeaking` (`"dừng đọc"`, `"tắt tiếng"`, `"im lặng"`, `"stop speaking"`) và `Replay` (`"đọc lại"`, `"nhắc lại"`, `"repeat"`); duyệt/bỏ qua 1 thẻ quyền (`"duyệt"`, `"duyet"`, `"1"`, `"approve"`, `"bỏ qua"`, `"2"`, `"skip"`); **câu > 4 từ chứa `"ok"` hoặc `"duyệt"` trả `DictatePrompt`** *(Review Focus #5)*; **`inline_permissions.len() > 1` với `"duyệt"` hoặc `"1"` trả `AmbiguousPermission`** *(Review Focus #5)*; `QuestionWizard` `SelectOption` (`"chọn 2"`, `"hai"`, `"option 1"`, `"chọn đề xuất"` khớp `(Recommended)` / `(Đề xuất)`), `SubmitQuestion`, `DenyPermission`, `CustomAnswer`.
- [ ] **Step 2: Chạy test xác nhận fail đúng lý do**
  - Run: `cargo test -p agent-desk-core voice settings_store::tests::voice_settings_default_save_load_and_corrupt_json_fallback`
  - Expected: FAIL vì chưa có module `voice` và method trên `SettingsStore`.
- [ ] **Step 3: Triển khai `settings.rs`, `sanitizer.rs`, `commands.rs`, `mod.rs`, `lib.rs`, `settings_store.rs`**
  - Dùng `#[serde(rename_all = "camelCase")]` và `#[serde(default)]` trên `VoiceSettings`.
  - Trong `sanitize_for_macos_say`, xóa/thay thế `[[` và `]]` bằng khoảng trắng, đồng thời loại bỏ dấu `-` dẫn đầu hoặc đặt khoảng trắng/lọc tiền tố giống flag (`-v`, `-f`, `-o`, ...) nếu text bắt đầu bằng `-`. *(Vì gọi `say -f -` qua stdin vẫn có thể gặp embedded command `[[...]]`.)*
  - Trong `commands.rs`, tái sử dụng `crate::spotlight::normalize_search_text`, lọc ký tự dấu câu thành khoảng trắng đơn, giới hạn `MAX_COMMAND_WORDS = 4`. Chú ý: kiểm tra `is_ask_tool(&perm.tool_name) || !perm.questions.is_empty()` giống `PermissionCard` bên Go/Web.
  - `SettingsStore::load_voice_settings` và `save_voice_settings` dùng bucket `"setting"`, key `VOICE_SETTINGS_KEY = "voice_settings_v1"`, luôn gọi `normalize()`.
- [ ] **Step 4: Chạy test xác nhận pass**
  - Run: `cargo test -p agent-desk-core voice settings_store::tests::voice_settings_default_save_load_and_corrupt_json_fallback`
  - Expected: PASS (0 warning).
- [ ] **Step 5: Commit**
  - `git checkout -b feat/stage5d1-voice-mobile-and-desktop-tts` *(nếu chưa ở nhánh này)*
  - `git add crates/core/src/lib.rs crates/core/src/settings_store.rs crates/core/src/voice/`
  - `git commit -m "feat(core): add voice settings, sanitizer, command parser, and state.db persistence"`

---

### Task 2: Desktop Voice Runtime & macOS `/usr/bin/say` Backend (`crates/core`)

**Files:**
- Create: `crates/core/src/voice/engine.rs`
- Modify: `crates/core/src/voice/mod.rs` (export `pub mod engine;`)

**Interfaces:**
- Consumes: `voice::settings::{VoiceLang, rate_to_macos_wpm}`, `voice::sanitizer::{sanitize_for_macos_say, split_speech_chunks}`.
- Produces:
  - `SystemVoiceInfo { id: String, name: String, locale: String }`
  - `SpeechPriority` (`Normal`, `High`), `SpeechRequest { id: String, text: String, priority: SpeechPriority, message_key: Option<String>, lang: VoiceLang, voice_id: String, rate: f32 }`, `SpeakOutcome` (`Completed`, `Cancelled`).
  - `VoiceRuntimeEvent` (`VoicesLoaded(Vec<SystemVoiceInfo>)`, `SpeechStarted { id: String, message_key: Option<String> }`, `SpeechFinished { id: String, completed: bool }`, `SpeechError { id: String, message: String }`).
  - Traits: `DesktopTtsBackend: Send + Sync` (`list_voices`, `speak`, `stop`), `DesktopSttBackend: Send + Sync` (`is_supported(&self) -> bool`, `start`, `stop`), `NoopSttBackend` (`is_supported() == false`).
  - `parse_say_voices_output(stdout: &str) -> Vec<SystemVoiceInfo>`
  - `select_best_voice<'a>(voices: &'a [SystemVoiceInfo], lang: VoiceLang, requested_id: &str) -> Option<&'a SystemVoiceInfo>`
  - `MacOsSayBackend::new() -> Self` *(chạy `/usr/bin/say -r <wpm> [-v <voice>] -f -` qua stdin piped, lưu `Arc<Mutex<Option<Child>>>`, `stop()` đánh dấu cờ hủy + `kill()` + `wait()`, `Drop` dọn sạch)*
  - `DesktopVoiceRuntime::new(backend: Arc<dyn DesktopTtsBackend>) -> (Self, std::sync::mpsc::Receiver<VoiceRuntimeEvent>)` với `enqueue(&self, req: SpeechRequest)`, `stop_speaking(&self)`, `refresh_voices(&self)`, `Drop` dừng backend & join worker thread.

- [ ] **Step 1: Viết các unit test thất bại (RED)**
  - `parse_say_voices_output_handles_multiword_names_and_locales`: parse output mẫu thật của `say -v '?'` (`Albert`, `Bad News`, `Good News`, `Linh vi_VN`, `Samantha en_US`), chuẩn hóa `_` → `-`, bỏ qua dòng trống/lỗi.
  - `select_best_voice_avoids_novelty_voices_for_default_en_us`: với `requested_id = ""` và danh sách có `Albert`, `Bad News`, `Samantha`, chọn `Samantha` cho `EnUs` và `Linh` cho `ViVn`; khi `requested_id = "Bad News"` thì trả đúng `Bad News` *(Review Focus #2)*.
  - `runtime_plays_chunks_sequentially_and_emits_lifecycle_events`: text > 180 ký tự được tách chunk, phát `SpeechStarted` rồi `SpeechFinished { completed: true }`.
  - `runtime_high_priority_preempts_normal_and_drops_queued_normals`: `High` gọi `backend.stop()`, loại mọi mục `Normal` đang chờ, mục `High` cùng mức xếp nối tiếp, giới hạn hàng đợi `5`.
  - `runtime_stop_speaking_cancels_active_and_clears_queue`.
  - `runtime_refresh_voices_emits_voices_loaded_off_thread`.
  - `noop_stt_backend_is_unsupported` và `runtime_drop_stops_backend_and_joins_cleanly` (dùng fake backend đồng bộ qua channel có timeout, tuyệt đối không phát âm thanh thật).
- [ ] **Step 2: Chạy test xác nhận fail**
  - Run: `cargo test -p agent-desk-core voice::engine`
  - Expected: FAIL vì chưa có `engine.rs`.
- [ ] **Step 3: Triển khai `crates/core/src/voice/engine.rs` và export trong `mod.rs`**
  - Dùng `#[cfg(target_os = "macos")]` cho phần spawn `/usr/bin/say` (trả `Err` an toàn trên non-macOS), tách thuần `parse_say_voices_output` và `select_best_voice`.
  - Bảng điểm `select_best_voice`: khớp locale đầy đủ `+100`, prefix `+50`; `ViVn` cộng `Linh`/`Enhanced`/`Premium`; `EnUs` cộng `Samantha`/`Ava`/`Allison`/`Alex`/`Nicky`/`Enhanced`/`Premium`; trừ điểm mạnh danh sách giọng hiệu ứng (`Albert`, `Bad News`, `Bahh`, `Bells`, `Boing`, `Bubbles`, `Cellos`, `Good News`, `Jester`, `Junior`, `Kathy`, `Organ`, `Ralph`, `Superstar`, `Trinoids`, `Whisper`, `Wobble`, `Zarvox`).
  - Trong worker thread của `DesktopVoiceRuntime`, dùng `Condvar` + `Mutex` + `generation: u64` để khi `stop_speaking()` hoặc `High` preempt gọi `backend.stop()` bên ngoài mutex queue, không deadlock và không bị race kết thúc chunk cũ đè trạng thái mục mới.
  - Luôn gọi `sanitize_for_macos_say` trước khi ghi vào stdin của `say -f -`.
  - Khi `req.voice_id.is_empty()` ở backend thật, `MacOsSayBackend` tự dùng cache danh sách giọng đã load để chọn qua `select_best_voice`.
- [ ] **Step 4: Chạy test xác nhận pass**
  - Run: `cargo test -p agent-desk-core voice::engine`
  - Expected: PASS (0 warning).
- [ ] **Step 5: Commit**
  - `git add crates/core/src/voice/engine.rs crates/core/src/voice/mod.rs`
  - `git commit -m "feat(core): add desktop voice runtime and macOS say TTS backend"`

---

### Task 3: Mobile PWA Pure Voice Modules — Settings, Sanitizer, Commands & Engine (`web/src/lib/` + `web/tests/`)

**Files:**
- Create: `web/src/lib/voiceSettings.ts`
- Create: `web/src/lib/voiceSanitizer.ts`
- Create: `web/src/lib/voiceCommands.ts`
- Create: `web/src/lib/voiceEngine.ts`
- Test: `web/tests/voiceSettings.test.ts`
- Test: `web/tests/voiceSanitizer.test.ts`
- Test: `web/tests/voiceCommands.test.ts`
- Test: `web/tests/voiceEngine.test.ts`

**Interfaces:**
- Consumes: `web/src/types.ts` (`ChatMessage`, `PendingPermissionInfo`, `Session`), `web/src/lib/questions.ts` (`extractQuestionsFromPermission`, `splitRecommendedOption` trả `{ isRecommended, label }`).
- Produces:
  - `voiceSettings.ts`: `VOICE_SETTINGS_STORAGE_KEY = "agent_desk_voice_settings_v1"`, `LEGACY_VOICE_SETTINGS_STORAGE_KEY = "agent_manager_voice_settings_v1"`, `DEFAULT_VOICE_SETTINGS`, `VoiceLang`, `VoiceInputMode`, `VoiceAnnounceScope`, `VoiceCompletionVerbosity`, `VoiceSettings`, `normalizeVoiceSettings(raw)`, `loadVoiceSettings(storage?)`, `saveVoiceSettings(patch, current?, storage?)`.
  - `voiceSanitizer.ts`: `VoiceConfirmationKind`, `TEST_VOICE_SAMPLES`, `formatProjectNameForSpeech(projectName?)`, `sanitizeForSpeech(markdown, opts?)`, `splitSpeechChunks(text, maxChunkChars?)`, `buildCompletionAnnouncement(session, lastAssistantMessage, lang?, verbosity?)`, `buildCompletionCountAnnouncement(count, lang?, projectNames?)`, `buildPermissionAnnouncement(permission, stepIndex?, lang?, projectName?)`, `buildErrorAnnouncement(session, lang?)`, `buildCommandConfirmation(kind, lang?, detail?)`.
  - `voiceCommands.ts`: `VoiceCommandResult`, `ParseVoiceCommandContext`, `parseVoiceCommand(transcript, context)`.
  - `voiceEngine.ts`: `VoiceCapabilities`, `SpeechQueueItem`, `ListenCallbacks`, `VoiceEngine`, `CreateVoiceEngineDeps`, `getVoiceCapabilities(win?, nav?)`, `createVoiceEngine(deps?)`.

- [ ] **Step 1: Viết 4 file test thất bại (RED)**
  - `voiceSettings.test.ts`: mặc định `lang: "vi-VN"`, `rate: 1.05`, `completionVerbosity: "short"`, `announceScope: "all_sessions"`; đọc fallback từ `agent_manager_voice_settings_v1` khi chưa có key mới và ưu tiên key mới khi có cả hai; kẹp `rate` về `[0.8, 1.5]` và fallback JSON hỏng.
  - `voiceSanitizer.test.ts`: xóa fenced code + fallback code-only (`vi-VN`/`en-US`), lọc markdown/URL/path giữ `snake_case`, cắt câu có/không cue, `short`/`brief`/`full`, đếm phiên hoàn tất theo dự án, `buildPermissionAnnouncement(perm, 0, "vi-VN", "agent-desk")` cho `ask_question` (>4 option) và tool approval, dùng đúng `splitRecommendedOption(...).isRecommended`.
  - `voiceCommands.test.ts`: khớp VI có dấu/không dấu & EN, phím tắt số `"1"` (duyệt) / `"2"` (bỏ qua); **câu > 4 từ chứa `"ok"` / `"duyệt"` trả `dictate_prompt`** *(Review Focus #5)*; **`inlinePermissions.length > 1` với `"duyệt"` / `"1"` trả `ambiguous_permission`** *(Review Focus #5)*; `QuestionWizard` options, `"chọn đề xuất"` khớp `(Recommended)` / `(Đề xuất)`, `custom_answer`.
  - `voiceEngine.test.ts` (mock thuần `win`/`nav` + fake timers, 0 package mới): `getVoiceCapabilities` (secureContext/HTTP); `unlockTts()` gọi `speak(" ")` không gọi `cancel()` đồng bộ ngay sau đó; **chia chunk `<= 180`, chunk mất `onend` tự qua chunk kế nhờ watchdog và bỏ qua `onend` trễ bằng token** *(Review Focus #4)*; `high` preempt `normal` và xóa `normal` chờ; **`enqueueSpeech` hủy STT đang chạy & `startListening` hủy TTS đang chạy** *(Review Focus #4)*; `setWakeLock(true/false)`.
- [ ] **Step 2: Chạy test xác nhận fail**
  - Run: `node --experimental-strip-types --test web/tests/voiceSettings.test.ts web/tests/voiceSanitizer.test.ts web/tests/voiceCommands.test.ts web/tests/voiceEngine.test.ts`
  - Expected: FAIL vì các module chưa tồn tại.
- [ ] **Step 3: Triển khai 4 module thuần trong `web/src/lib/`**
  - Import nội bộ dùng đuôi `.ts` và `import type` cho type.
  - Thông báo lỗi STT trong `voiceEngine.ts` dùng Tiếng Việt ngắn gọn, rõ ràng.
  - Trong `voiceSanitizer.ts` và `voiceCommands.ts`, đổi cách đọc field `splitRecommendedOption(opt).isRecommended` (khác `.recommended` của `agent-manager`).
  - Trong `voiceSanitizer.ts`, nhận tham số `projectName` tường minh cho `buildPermissionAnnouncement` vì `PendingPermissionInfo` bên `agent-desk` không có sẵn `projectName`.
- [ ] **Step 4: Chạy test xác nhận pass**
  - Run: `node --experimental-strip-types --test web/tests/voiceSettings.test.ts web/tests/voiceSanitizer.test.ts web/tests/voiceCommands.test.ts web/tests/voiceEngine.test.ts`
  - Expected: PASS.
- [ ] **Step 5: Commit**
  - `git add web/src/lib/voiceSettings.ts web/src/lib/voiceSanitizer.ts web/src/lib/voiceCommands.ts web/src/lib/voiceEngine.ts web/tests/voiceSettings.test.ts web/tests/voiceSanitizer.test.ts web/tests/voiceCommands.test.ts web/tests/voiceEngine.test.ts`
  - `git commit -m "feat(web): add voice settings, sanitizer, commands, and browser voice engine"`

---

### Task 4: Mobile PWA Voice Dispatch, Event Tracker & React Runtime Provider (`web/src/lib/` + `web/tests/`)

**Files:**
- Create: `web/src/lib/voiceDispatch.ts`
- Create: `web/src/lib/voiceEvents.ts`
- Create: `web/src/lib/useVoiceRuntime.tsx`
- Test: `web/tests/voiceDispatch.test.ts`
- Test: `web/tests/voiceEvents.test.ts`

**Interfaces:**
- Consumes: các module từ Task 3 + `web/src/lib/questions.ts` (`extractQuestionsFromPermission`, `isStepAnswered`, `QuestionWizardDraft`) + `web/src/types.ts` (`ChatMessage`, `PendingPermissionInfo`, `Session`, `effectivePermissionSessionId`).
- Produces:
  - `voiceDispatch.ts`: `MULTI_PERMISSION_VOICE_HINT`, `appendTranscriptToPrompt(current, transcript)`, `DispatchVoiceTranscriptOptions`, `dispatchVoiceTranscript(opts)`.
  - `voiceEvents.ts`: `VoiceEvent` (`completed` | `permission` | `error`), `SeenKeyTracker`, `createSeenKeyTracker(maxSize = 250)`, `VoiceEventTracker`, `createVoiceEventTracker()` với các phương thức:
    - `seedFromSnapshot(sessions: Session[], permissions: PendingPermissionInfo[]): void`
    - `onTurnStarted(sessionId: string): void`
    - `onTurnCompleted(input: { sessionId: string; cancelled: boolean; error: string | null; assistantText?: string; session?: Session | null }): VoiceEvent[]`
    - `onPermissionRequested(perm: PendingPermissionInfo, sessions: Session[]): VoiceEvent[]`
    - `onSnapshotLoaded(sessions: Session[], permissions: PendingPermissionInfo[], sessionErrors?: Record<string, string>): VoiceEvent[]`
  - `useVoiceRuntime.tsx`: `TAP_MIC_REPLY_HINT`, `VoiceViewContext` (`{ screen: "chat" | "subagent" | "other"; activeSessionId: string | null; activeSubagentId: string | null }`), `VoiceRuntimeValue`, `VoiceRuntimeProvider`, `useVoiceRuntime()`.

- [ ] **Step 1: Viết test thất bại cho `voiceDispatch` và `voiceEvents` (RED)**
  - `voiceDispatch.test.ts`: `appendTranscriptToPrompt` (chuỗi rỗng / khoảng trắng cuối / nối cách); `voiceCommands: false` gọi `onDictatePrompt` hoặc đặt hint ở subagent; `stop_speaking` / `replay`; `ambiguous_permission` đặt `MULTI_PERMISSION_VOICE_HINT` không gọi `decidePermission`; tool approve/deny; `QuestionWizard` single-select + `autoSend: true` (bước giữa tự chuyển, bước cuối tự gửi); multi-select hoặc `autoSend: false` (toggle + xác nhận `waitForConfirm: true` + `autoListenAfter: true`); `custom_answer`; `submit_question` khi chưa trả lời sẽ báo hint không gửi.
  - `voiceEvents.test.ts`:
    - `seedFromSnapshot` lần đầu không phát sự kiện nào.
    - **`onTurnCompleted({ cancelled: true })` rồi `onSnapshotLoaded` thấy `running -> idle` với `updatedAt` khác → phát 0 sự kiện** *(Review Focus #1)*.
    - **`onTurnCompleted({ cancelled: false, assistantText })` phát đúng 1 sự kiện mang `assistantText`, rồi `onSnapshotLoaded` ngay sau đó phát 0 sự kiện trùng** *(Review Focus #1)*.
    - `onTurnStarted(sessionId)` xóa cờ `realtimeHandledTargets` để lượt sau đọc bình thường.
    - Phiên chạy ngoài ACP (`running -> idle`), subagent (`running -> completed`/`error`), và permission mới phát hiện qua `onSnapshotLoaded` phát đúng 1 lần và khử trùng qua `SeenKeyTracker`.
- [ ] **Step 2: Chạy test xác nhận fail**
  - Run: `node --experimental-strip-types --test web/tests/voiceDispatch.test.ts web/tests/voiceEvents.test.ts`
  - Expected: FAIL vì file chưa tồn tại.
- [ ] **Step 3: Triển khai `voiceDispatch.ts`, `voiceEvents.ts`, `useVoiceRuntime.tsx`**
  - Trong `useVoiceRuntime.tsx`, cung cấp `voiceSettings`, `updateVoiceSettings`, `voiceSettingsModalOpen`, `setVoiceSettingsModalOpen`, `capabilities`, `audioUnlocked`, `speaking`, `speakingMessageId`, `listening`, `interimTranscript`, `statusHint`, `availableVoices`, `unlockAudio`, `clearStatusHint`, `setStatusHint`, `speakMessage`, `speakConfirmation`, `speakPermissionStep`, `replayLastAnnouncement`, `stopSpeaking`, `startListening`, `stopListening`, `testVoice`, `emitVoiceEvents`, `registerActiveMessagesProvider`, `registerAutoListenHandler`.
  - Xử lý iOS unlock thụ động qua `click`/`touchend`/`keydown` (`capture: true, passive: true`), subtle WebAudio chime khi iOS chặn `auto_listen` (kèm `TAP_MIC_REPLY_HINT`), `visibilitychange` dừng STT/TTS và nhả Wake Lock, đổi route hủy STT (và hủy TTS khi `announceScope === "active_chat"`), `AUTO_LISTEN_ECHO_GUARD_MS = 400`, dọn dẹp khi unmount.
  - Khi `active` completion không có `assistantText` từ stream và `completionVerbosity !== "short"`, đọc tin nhắn assistant cuối từ `activeMessagesProvider` (fallback `event.summary`).
- [ ] **Step 4: Chạy test & typecheck xác nhận pass**
  - Run: `node --experimental-strip-types --test web/tests/voiceDispatch.test.ts web/tests/voiceEvents.test.ts && cd web && npm run typecheck`
  - Expected: PASS, 0 lỗi TS.
- [ ] **Step 5: Commit**
  - `git add web/src/lib/voiceDispatch.ts web/src/lib/voiceEvents.ts web/src/lib/useVoiceRuntime.tsx web/tests/voiceDispatch.test.ts web/tests/voiceEvents.test.ts`
  - `git commit -m "feat(web): add voice transcript dispatcher, event dedup tracker, and VoiceRuntimeProvider"`

---

### Task 5: Mobile PWA Voice UI Components & Styles (`web/src/components/` & `web/src/styles.css`)

**Files:**
- Create: `web/src/components/VoiceSettingsPanel.tsx`
- Create: `web/src/components/VoiceSettingsModal.tsx`
- Create: `web/src/components/VoiceStatusStrip.tsx`
- Modify: `web/src/styles.css`

**Interfaces:**
- Consumes: `useVoiceRuntime()` từ `../lib/useVoiceRuntime.tsx`, types từ `../lib/voiceSettings.ts`.
- Produces:
  - `VoiceSettingsPanel({ standalone?: boolean; onClose?: () => void })`
  - `VoiceSettingsModal()`
  - `VoiceStatusStrip({ compact?: boolean; embedded?: boolean; hideSpeaking?: boolean; hideHint?: boolean })`

- [ ] **Step 1: Tạo `VoiceSettingsPanel.tsx`**
  - Toàn bộ nhãn Tiếng Việt đồng nhất `SettingsSheet`.
  - Banner cảnh báo khi `!capabilities.secureContext || !capabilities.sttSupported`: nhắc bật HTTPS tunnel (ngrok/Tailscale) từ mục **Truy cập từ xa** của Agent Desk (không nhắc `./run.sh tailscale-https`).
  - 3 nhóm: **Chung** (bật/tắt chế độ Voice gọi `unlockAudio()` đồng bộ khi bật, ngôn ngữ `vi-VN`/`en-US`, giữ sáng màn hình), **Đọc văn bản (TTS)** (tự động đọc, mức độ hoàn tất `Chỉ báo đã xong`/`Tóm tắt`/`Đầy đủ`, phạm vi `Phiên đang mở`/`Tất cả phiên`, dropdown giọng đọc, slider tốc độ `0.8x..1.5x` bước `0.05` + nút `Nghe thử`), **Nhập giọng nói (STT)** (`Chạm để nói`/`Tự nghe sau khi đọc`, tự gửi sau khi nói, lệnh thoại duyệt & trả lời).
- [ ] **Step 2: Tạo `VoiceSettingsModal.tsx` và `VoiceStatusStrip.tsx`**
  - `VoiceSettingsModal`: đóng khi bấm backdrop hoặc nhấn `Escape`.
  - `VoiceStatusStrip`: pill mở khóa âm thanh iOS (`Chạm để bật âm thanh Voice`), pill `Đang đọc...` (equalizer 3 thanh + `Dừng`), pill `Đang nghe...` (chấm nhấp nháy + `interimTranscript` + `Dừng`), pill gợi ý có nút đóng.
- [ ] **Step 3: Thêm CSS vào `web/src/styles.css`**
  - Theo biến màu dark/light hiện có, đảm bảo vùng chạm tối thiểu `36px` trên iOS Safari PWA, không tràn ngang ở màn hình hẹp.
- [ ] **Step 4: Chạy typecheck xác nhận pass**
  - Run: `cd web && npm run typecheck`
  - Expected: 0 error.
- [ ] **Step 5: Commit**
  - `git add web/src/components/VoiceSettingsPanel.tsx web/src/components/VoiceSettingsModal.tsx web/src/components/VoiceStatusStrip.tsx web/src/styles.css`
  - `git commit -m "feat(web): add VoiceSettingsPanel, VoiceSettingsModal, and VoiceStatusStrip components"`

---

### Task 6: Mobile PWA App & Screen Wiring (`web/src/`) + Build `web/dist/`

**Files:**
- Modify: `web/src/App.tsx`
- Modify: `web/src/components/SessionDetail.tsx`
- Modify: `web/src/components/SubagentDetail.tsx`
- Modify: `web/src/components/NewSessionSheet.tsx`
- Modify: `web/src/components/SettingsSheet.tsx`

**Interfaces:**
- Consumes: toàn bộ export từ Task 3–5 (`VoiceRuntimeProvider`, `useVoiceRuntime`, `createVoiceEventTracker`, `dispatchVoiceTranscript`, `appendTranscriptToPrompt`, `sanitizeForSpeech`, `VoiceSettingsPanel`, `VoiceSettingsModal`, `VoiceStatusStrip`).
- Produces: Mobile PWA Voice hoạt động đầu-cuối trên mọi màn hình và đóng gói sẵn trong `web/dist/`.

- [ ] **Step 1: Nối `VoiceRuntimeProvider`, tracker & modal trong `web/src/App.tsx`**
  - Tách inner component `AppContent` bọc trong `<VoiceRuntimeProvider>` (hoặc wrapper truyền `viewContext: VoiceViewContext`, `sessions`, `pendingPermissions`).
  - Dùng `voiceTrackerRef = useRef(createVoiceEventTracker())` và `voiceInitializedRef = useRef(false)`:
    - Trong `applyAcpEvent`: gọi `onTurnStarted(sessionId)` ở `turnStarted`; chụp `assistantText = streamingTurnsRef.current[sessionId]?.assistantText` **trước khi xóa turn** ở `turnCompleted` và phát `onTurnCompleted({ sessionId, cancelled: event.data.cancelled, error: event.data.error, assistantText, session })`; gọi `onPermissionRequested(perm, sessionsRef.current)` ở `permissionRequested`.
    - Trong `loadState()`: lần đầu chỉ gọi `seedFromSnapshot` và bật `voiceInitializedRef.current = true`; các lần sau gọi `onSnapshotLoaded(nextSessions, nextPerms, sessionErrorsRef.current)` và phát qua `emitVoiceEvents`.
  - Hiện `<VoiceStatusStrip compact />` toàn cục khi đang ở ngoài `SessionDetail`/`SubagentDetail`; mount `<VoiceSettingsModal />`.
- [ ] **Step 2: Nối Voice vào `SessionDetail.tsx`, `SubagentDetail.tsx`, `NewSessionSheet.tsx`, `SettingsSheet.tsx`**
  - `SessionDetail.tsx`: thêm nút bật/tắt Voice nhanh (gọi `unlockAudio()` khi bật) + nút mở `VoiceSettingsModal` trong `.detail-header-bar`; `<VoiceStatusStrip embedded />` ngay trên `.composer`; nút Mic trong `.composer-row` khi `voiceSettings.enabled && capabilities.sttSupported`; nút loa `Đọc` / `Dừng` ở tin nhắn assistant có văn bản sau sanitize; đăng ký `activeMessagesProvider` và `autoListenHandler` qua refs tươi; gọi `speakPermissionStep` khi `QuestionWizardCard` đổi `stepIndex`; hỗ trợ `handleSend(overridePrompt?)` cho `autoSend: true` (giữ nguyên `Enter`/IME/`/`/`@`/attachments).
  - `SubagentDetail.tsx`: tương tự `SessionDetail` cho header bar, `<VoiceStatusStrip embedded />` trên `.subagent-footer`, nút loa trên tin nhắn assistant, `activeMessagesProvider`, `autoListenHandler` (`isSubagentView: true`), đổi bước `QuestionWizardCard`; thêm nút Mic gọn trong `.subagent-footer` khi `voiceSettings.enabled && capabilities.sttSupported && subagentPermissions.length === 1`.
  - `NewSessionSheet.tsx`: thêm nút Mic `Nói yêu cầu` trong `.composer-toolbar` khi `voiceSettings.enabled && capabilities.sttSupported`, nối chữ qua `appendTranscriptToPrompt` (không bao giờ tự submit), tự dừng nghe khi đóng sheet.
  - `SettingsSheet.tsx`: thêm mục **Điều khiển giọng nói (Voice)** nhúng `<VoiceSettingsPanel standalone />`.
- [ ] **Step 3: Chạy toàn bộ test Web, typecheck & build `web/dist/`**
  - Run: `node --experimental-strip-types --test web/tests/*.test.ts && cd web && npm run typecheck && npm run build`
  - Expected: toàn bộ test PASS, 0 error TS/Vite, `web/dist/` được cập nhật.
- [ ] **Step 4: Commit**
  - `git add web/src/App.tsx web/src/components/SessionDetail.tsx web/src/components/SubagentDetail.tsx web/src/components/NewSessionSheet.tsx web/src/components/SettingsSheet.tsx web/dist/` *(chỉ stage `web/dist/` nếu repo đang track `web/dist/`)*
  - `git commit -m "feat(web): integrate voice runtime and controls across Mobile PWA screens"`

---

### Task 7: Desktop GPUI Pure Voice State & `AgentDeskState` Extensions (`crates/app`)

**Files:**
- Create: `crates/app/src/voice_state.rs`
- Modify: `crates/app/src/main.rs` (thêm `mod voice_state;`)
- Modify: `crates/app/src/state.rs` (thêm `ActiveModal::VoiceSettings`, 4 `SpotlightActionKind`, trường `pub voice: DesktopVoiceState` trên `AgentDeskState`, và 4 lệnh Spotlight tương ứng)

**Interfaces:**
- Consumes: `agent_desk_core::voice::{settings::*, sanitizer::*, engine::{SpeechPriority, SystemVoiceInfo}}`, `agent_desk_core::acp::PendingPermissionInfo`, `agent_desk_core::models::{ChatMessage, Session, SessionStatus}`, `crate::split_layout::{SplitLeafTarget, SplitWorkspaceLayout}`, `crate::state::{AgentDeskState, ChatViewMode}`.
- Produces:
  - `VoiceTarget`: `Session { session_id: String } | Subagent { parent_session_id: String, subagent_id: String }` (kèm `key(&self) -> String`).
  - `PlannedSpeech { text: String, priority: SpeechPriority, message_key: Option<String>, record_as_last: bool }`.
  - `resolve_active_voice_target(state: &AgentDeskState) -> Option<VoiceTarget>` *(kiểm tra trực tiếp `focused_leaf().target` của `SplitWorkspaceLayout` khi Split đang bật, không dùng `focused_session_id()` vốn gộp `Subagent` về cha)*.
  - `DesktopVoiceState`: `new(settings)`, `apply_settings_patch`, `set_available_voices`, `set_voices_loading`, `set_speaking`, `set_status_hint`, `seed_from_snapshot`, `record_turn_started`, `plan_turn_completed_speech`, `plan_permission_speech`, `plan_question_step_speech`, `plan_snapshot_diff_speech`, `should_cancel_on_target_change`, `can_speak_message`, `mark_seen_key`.

- [ ] **Step 1: Viết các unit test thất bại trong `crates/app/src/voice_state.rs` (RED)**
  - `resolve_active_voice_target_single_and_split_subagent`: single-pane `Chat` → `Session`, `Subagent` → `Subagent`, `Diff`/`Workflows`/`PullRequests`/`Extensions` → `None`; **Split Workspace focus `SplitLeafTarget::Subagent` trong khi `chat_view_mode == Chat` vẫn trả đúng `VoiceTarget::Subagent`** *(Review Focus #3)*.
  - `cancelled_turn_and_completed_turn_suppress_snapshot_duplicate`: **`plan_turn_completed_speech(cancelled = true)` trả `None`, cập nhật baseline và chặn `plan_snapshot_diff_speech` ngay sau đó** *(Review Focus #1)*; **`cancelled = false` trả `Some(PlannedSpeech)` dùng `assistant_text` đã chụp (fallback `session.summary`) và chặn trùng ở snapshot ngay sau đó** *(Review Focus #1)*; `record_turn_started` xóa cờ chặn cho lượt kế tiếp.
  - `snapshot_diff_external_completion_and_background_batch`: `seed_from_snapshot` không phát gì; chuyển `running -> idle` ngoài ACP đọc đầy đủ nếu là active target, gom số lượng kèm tên dự án nếu là background dưới `AllSessions`, bỏ qua dưới `ActiveChat`.
  - `permission_and_question_step_dedup_and_advance`: `SpeechPriority::High`, dedup `permission:<id>:<step>`, tăng `step_index` sẽ đọc câu hỏi mới.
  - `should_cancel_on_target_change_only_in_active_chat`: **true khi đổi focus giữa hai pane ở chế độ `ActiveChat`** *(Review Focus #3)*; false dưới `AllSessions`.
  - `can_speak_message_filters_non_assistant_and_code_only_properly` (trả `true` cho assistant có text hoặc fallback code-only khi `settings.enabled == true`, `false` cho user/system/tool-only hoặc khi `enabled == false`).
- [ ] **Step 2: Chạy test xác nhận fail**
  - Run: `cargo test -p agent-desk-app voice_state` *(kèm `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` nếu cần)*
  - Expected: FAIL vì chưa có `voice_state.rs`.
- [ ] **Step 3: Triển khai `voice_state.rs`, nối `main.rs` và `state.rs`**
  - Dùng `VecDeque<String>` + `HashSet<String>` cho `seen_keys` tối đa 250 phần tử để tránh rò rỉ bộ nhớ.
  - Thêm 4 `SpotlightActionKind`: `ToggleVoiceMode`, `OpenVoiceSettings`, `StopVoiceSpeaking`, `ReplayVoiceAnnouncement`.
  - Đảm bảo khớp đầy đủ mọi `match` trên `ActiveModal` và `SpotlightActionKind` trong `crates/app`.
- [ ] **Step 4: Chạy test xác nhận pass**
  - Run: `cargo test -p agent-desk-app voice_state`
  - Expected: PASS (0 warning).
- [ ] **Step 5: Commit**
  - `git add crates/app/src/voice_state.rs crates/app/src/main.rs crates/app/src/state.rs`
  - `git commit -m "feat(app): add pure DesktopVoiceState, active split-pane resolver, and Spotlight voice actions"`

---

### Task 8: Desktop GPUI Voice UI, Runtime Wiring, Roadmap Update & Full Verification Gate (`crates/app` + `docs/`)

**Files:**
- Create: `crates/app/src/voice_view.rs`
- Modify: `crates/app/src/main.rs` (thêm `mod voice_view;`)
- Modify: `crates/app/src/view.rs`
- Modify: `crates/app/src/desktop_ux_view.rs` (gọi `handle_voice_target_changed` khi đổi/cycle pane focus)
- Modify: `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md` (đánh dấu hoàn thành 5D-1, ghi mở 5D-2)

**Interfaces:**
- Consumes: `agent_desk_core::voice::{engine::{DesktopVoiceRuntime, MacOsSayBackend, SpeechRequest, VoiceRuntimeEvent}, sanitizer::*, settings::*}`, `crate::voice_state::*`, `SettingsStore::{load_voice_settings, save_voice_settings}`.
- Produces: Desktop GPUI Voice TTS & UI hoàn chỉnh (modal `ActiveModal::VoiceSettings`, nút header/sidebar, Voice Status Strip, nút loa đọc/dừng từng tin nhắn assistant, 4 lệnh Spotlight, reactive `voice_event_pump_task`, hook dừng đọc khi đổi pane focus ở chế độ `ActiveChat`).

- [ ] **Step 1: Tạo `crates/app/src/voice_view.rs`**
  - Handlers trên `AgentDeskView`: `handle_toggle_voice_enabled`, `open_voice_settings_modal`, `handle_update_voice_settings` (lưu `SettingsStore::save_voice_settings`), `handle_refresh_voice_list`, `handle_speak_message`, `handle_stop_voice_speaking`, `handle_replay_voice_announcement`, `handle_test_voice`, `handle_voice_runtime_event`, `dispatch_planned_voice_speech`, `handle_voice_target_changed`.
  - Render helpers: `render_voice_settings_modal` (3 nhóm **Chung**, **Đọc văn bản (TTS)** có chọn giọng macOS `say` + nút làm mới + `-`/`1.05x`/`+` + `Nghe thử` + `Dừng đọc`, **Nhập giọng nói (STT)** lưu sẵn cấu hình và ghi chú rõ Micro native kích hoạt ở nhịp **5D-2**, hiện có thể dùng macOS Dictation `Fn × 2`), `render_voice_status_strip(compact)`, `render_voice_header_controls(id_prefix)`, `render_message_speak_button(msg_key, content)`.
- [ ] **Step 2: Nối runtime & UI trong `crates/app/src/view.rs` và `crates/app/src/desktop_ux_view.rs`**
  - Thêm các trường trên `AgentDeskView`: `voice_runtime: DesktopVoiceRuntime`, `_voice_event_pump_task: gpui::Task<()>`, `voice_settings_modal_scroll: ScrollHandle`, `last_voice_target: Option<VoiceTarget>`.
  - Khởi tạo từ `SettingsStore::load_voice_settings()` (fallback `VoiceSettings::default()`), dựng `DesktopVoiceRuntime::new(Arc::new(MacOsSayBackend::new()))`, chạy `voice_event_pump_task` giống mẫu `server_ui_pump_task` (dùng `cx.background_executor()` chờ `rx.recv()`), gọi `refresh_voices()`.
  - Nối `apply_acp_event` (chụp `assistant_text` trước khi `self.state.apply_acp_event` xóa turn; gọi `record_turn_started`, `plan_turn_completed_speech`, `plan_permission_speech`), `handle_server_ui_event` (`HookPermissionRequested`), `handle_step_question` (đọc bước kế `QuestionWizardDraft`), và `replace_snapshot_with_meta` (`seed_from_snapshot` lần đầu, `plan_snapshot_diff_speech` các lần sau).
  - Nối `ActiveModal::VoiceSettings` (render + đóng bằng `Escape`/backdrop), 4 action Spotlight, nút ở Sidebar footer, Chat Header & Subagent Header, `VoiceStatusStrip` (trong Chat/Subagent + pill gọn toàn cục khi đang đọc ở `Workflows`/`PullRequests`/`Extensions`), nút loa trong `render_message_item` (cả Chat và Subagent).
  - Gọi `handle_voice_target_changed` khi đổi session/view mode và ở cuối `handle_focus_split_pane` / `handle_cycle_split_pane` trong `desktop_ux_view.rs`.
- [ ] **Step 3: Cập nhật lộ trình `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md`**
  - Ghi rõ **Nhịp 5D-1** hoàn tất (Mobile PWA 2 chiều + lõi `crates/core/src/voice/` + Desktop TTS & UI Voice) và **Nhịp 5D-2** đang mở (Desktop native macOS `Speech.framework` STT + `Info.plist` TCC).
- [ ] **Step 4: Chạy toàn bộ cổng kiểm tra bắt buộc (0 error, 0 warning)**
  - `node --experimental-strip-types --test web/tests/*.test.ts`
  - `cd web && npm run typecheck && npm run build`
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace` *(kèm `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` nếu cần)*
  - `cargo build --bin agent-desk`
  - Expected: toàn bộ PASS, 0 warning, 0 error.
- [ ] **Step 5: Commit**
  - `git add crates/app/src/main.rs crates/app/src/voice_view.rs crates/app/src/view.rs crates/app/src/desktop_ux_view.rs docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md`
  - `git commit -m "feat(app): add Desktop GPUI voice settings, TTS runtime wiring, and UI controls"`
