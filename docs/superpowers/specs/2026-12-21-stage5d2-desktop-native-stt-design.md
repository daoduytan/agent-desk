# Thiết kế Chặng 5D-2 — Micro native trên Desktop macOS (`Speech.framework` + TCC `Info.plist`)

- **Ngày:** 2026-12-21
- **Repo đích:** `agent-desk-with-rust`
- **Nền tảng tham chiếu:** Chặng 5D-1 (`docs/superpowers/specs/2026-12-19-stage5d1-voice-mobile-and-desktop-tts-design.md`) và Mobile PWA (`web/src/lib/voiceDispatch.ts`, `voiceEngine.ts`, `useVoiceRuntime.tsx`).
- **Phạm vi:** Nhịp **5D-2** — hoàn thiện **Voice 2 chiều (TTS + STT + lệnh thoại)** đầy đủ trên **Desktop GPUI macOS**, tương đương Mobile PWA (**Chat**, **Subagent**, **New Session**, **PermissionCard**, **QuestionWizardCard**, `auto_listen`, `autoSend`, `VoiceStatusStrip` có *interim transcript*, Spotlight `Cmd+K`).
- **Không chạm:** `crates/server`, `web/`, `Cargo.toml`, `Cargo.lock` (**0 dependency Cargo/npm mới**, giữ nguyên **1 binary `agent-desk` duy nhất**).

---

## 1. Mục tiêu & Lý do

Sau Chặng 5D-1, Desktop GPUI đã có lõi `crates/core/src/voice/` (settings trong `state.db`, `sanitize_for_speech`, `parse_voice_command`, `DesktopVoiceRuntime` + `MacOsSayBackend`, trait giữ chỗ `DesktopSttBackend`/`NoopSttBackend`), toàn bộ UI Voice TTS và các tùy chọn STT lưu sẵn (`inputMode`, `autoSend`, `voiceCommands`, `lang`).

Chặng 5D-2 gắn tầng thu âm & nhận diện giọng nói **macOS native miễn phí** (`Speech.framework` + `AVFoundation.framework`) qua **Cách 1 (đã chốt)**:
- 1 file Objective-C gọn nhẹ (`crates/core/src/voice/macos_stt.m`, `-fobjc-arc`) compile tĩnh bằng `clang` có sẵn của Xcode trong `crates/core/build.rs`.
- Nhúng `crates/app/assets/Info.plist` vào section `__TEXT,__info_plist` của binary `agent-desk` qua `crates/app/build.rs` để macOS cấp quyền **Microphone** & **Speech Recognition** (TCC) mà không bị crash `SIGABRT`.
- Nối đầy đủ nút Mic và lệnh thoại vào mọi bề mặt giống Mobile PWA.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- **0 dependency mới:** không thêm `objc`, `objc2`, `cc` vào `Cargo.toml` / `Cargo.lock`.
- **1 binary `agent-desk` duy nhất:** không spawn helper binary riêng, không orphan process.
- **Đầy đủ bề mặt Desktop giống Mobile PWA:**
  - Nút **Mic** trong **Chat Composer** (gồm cả khi đang ở Split Pane focus `Session`).
  - Nút **Mic** gọn trong **Subagent footer** (khi đang có `1` permission/question chờ hoặc điều khiển lệnh thoại toàn cục `stop speaking`/`repeat`).
  - Nút **Mic** cạnh nhãn prompt trong **New Session** (chỉ nối text vào draft, không bao giờ tự tạo phiên).
  - Duyệt **PermissionCard** & **QuestionWizardCard** bằng lệnh thoại (`approve`, `skip`, `choose 1..N`, `recommended`, `custom answer`, `send`/`next`, `repeat`, `stop speaking`), bảo vệ `multi-permission` (`inline_permissions.len() > 1` → báo lỗi chạm trực tiếp, không duyệt nhầm).
  - **`VoiceStatusStrip`** (Chat, Subagent và pill toàn cục ở màn khác) hiển thị trạng thái `Listening...`, chữ tạm thời (`interim_transcript`), nút `Stop`, bên cạnh `Speaking...` / `Stop` / `Replay`.
  - **`auto_listen` + `autoSend` + echo prevention + barge-in:**
    - Bắt đầu nghe tự dừng TTS trước (barge-in).
    - Bắt đầu đọc TTS tự dừng STT trước (echo prevention).
    - Sau khi TTS kết thúc bình thường (`SpeechFinished { completed: true }`) khi cờ `auto_listen` đang được hẹn, chờ **400ms echo-guard timer** trước khi mở lại mic.
  - **Spotlight (`Cmd+K`):** thêm lệnh `ToggleVoiceListening` (`Voice: Start / Stop Listening`).
  - **Settings (`SettingsTab::Voice` & `ActiveModal::VoiceSettings`):** thay banner `"arrives in Stage 5D-2"` bằng trạng thái quyền thực tế (`Ready`, `Permission needed`, `Microphone denied`, `Speech recognition denied`, `Restricted`, `Not supported`) + nút `Request / Recheck Permission` và hướng dẫn mở System Settings khi bị từ chối.
- **Ngôn ngữ UI & lời đọc:** nhãn UI Desktop bằng **tiếng Anh** (đồng bộ UI Parts 1–5 + Settings Go-parity); lời đọc xác nhận TTS giữ **song ngữ `vi-VN` / `en-US`** theo `settings.lang`.
- **Unit test không cần micro thật:** mock `DesktopSttBackend` bao phủ toàn bộ echo-guard, barge-in, `auto_listen`, generation filtering, permission mapping và `dispatch_voice_transcript`.

### Non-Goals
- Không thêm wake word, không ghi/lưu file âm thanh ra đĩa.
- Không hỗ trợ lệnh thoại điều hướng toàn app (chuyển project/tab/workflow/PR/extensions).
- Không thay đổi REST/WS API của `crates/server` hay mã nguồn `web/`.
- Không yêu cầu STT chạy trên Linux/Windows (target non-macOS dùng `NoopSttBackend` an toàn).

### Anti-Goals (các lỗi cần chặn tuyệt đối)
- **TCC crash (`SIGABRT`):** binary `agent-desk` không được thiếu `NSMicrophoneUsageDescription` hoặc `NSSpeechRecognitionUsageDescription` trong `__TEXT,__info_plist`.
- **Crash ObjC `NSException` khi không có micro / sample rate 0Hz / format lệch:** bọc `@try / @catch` quanh thao tác `AVAudioEngine` (`inputNode`, `outputFormatForBus:`, `installTapOnBus:`, `startAndReturnError:`) và kiểm tra `format.sampleRate > 0 && format.channelCount > 0`.
- **Double-dispatch kết quả `final`:** mỗi phiên nghe có `generation: u64` tăng đơn điệu; callback muộn từ task cũ bị hủy hoặc gọi `stop()` trùng lặp đều bị bỏ qua (tối đa 1 `SttFinal` cho mỗi generation).
- **Vòng lặp vọng âm (echo loop):** không bao giờ cho phép `STT` và `TTS` cùng hoạt động song song; hủy timer `auto_listen` ngay khi đổi target/session, tắt Voice, đóng modal, người dùng bấm Mic/Stop, hoặc có TTS mới.
- **Chặn UI thread GPUI:** việc xin quyền, khởi tạo `SFSpeechRecognizer`, bắt đầu/dừng `AVAudioEngine` không được block luồng render GPUI.
- **Rò rỉ callback/pointer C ABI:** `userdata` pointer qua C ABI phải sống an toàn (`Arc::into_raw` / `Arc::from_raw` có cờ destroy rõ ràng) — không bao giờ dangling pointer khi `Drop`.
- **Tự tạo phiên khi nói trong New Session:** `NewSession` chỉ gọi `append_transcript_to_prompt`, tuyệt đối không auto-submit.
- **Tự duyệt nhầm khi có >1 permission/question chờ:** khi `inline_permissions.len() > 1`, giữ nguyên guard `MULTI_PERMISSION_VOICE_HINT` (tiếng Anh trên UI Desktop).

---

## 3. Kiến trúc chi tiết từng tầng

### 3.1. `crates/core/build.rs` & `crates/core/src/voice/macos_stt.m`

1. **`crates/core/build.rs`** (chỉ chạy logic build khi `CARGO_CFG_TARGET_OS == "macos"`):
   - Rerun triggers: `cargo:rerun-if-changed=src/voice/macos_stt.m`, `cargo:rerun-if-changed=build.rs`.
   - Tìm trình biên dịch `clang`: ưu tiên `std::env::var("CC")`, fallback `xcrun --find clang` (tôn trọng `DEVELOPER_DIR` nếu có).
   - Xác định arch theo `CARGO_CFG_TARGET_ARCH` (`aarch64` → `arm64`, `x86_64` → `x86_64`) và SDK path qua `xcrun --show-sdk-path`.
   - Compile: `clang -c -fobjc-arc -Wall -Wextra -Werror -O2 -mmacosx-version-min=12.0 -arch <arch> -isysroot <sdk> src/voice/macos_stt.m -o $OUT_DIR/macos_stt.o`.
   - Đóng gói tĩnh: `ar rcs $OUT_DIR/libagent_desk_macos_stt.a $OUT_DIR/macos_stt.o`.
   - Emit:
     - `cargo:rustc-link-search=native=$OUT_DIR`
     - `cargo:rustc-link-lib=static=agent_desk_macos_stt`
     - `cargo:rustc-link-lib=framework=Speech`
     - `cargo:rustc-link-lib=framework=AVFoundation`
     - `cargo:rustc-link-lib=framework=Foundation`

2. **`crates/core/src/voice/macos_stt.m`** (Objective-C ARC, C ABI siêu gọn):
   - Mã trạng thái quyền đồng nhất sang Rust `SttPermissionStatus`:
     - `0` = `NotDetermined`
     - `1` = `Authorized`
     - `2` = `MicDenied`
     - `3` = `SpeechDenied`
     - `4` = `Restricted`
     - `5` = `Unavailable`
   - Callback struct:
     ```c
     typedef void (*ad_stt_callback_t)(
         void *ctx,
         uint64_t generation,
         int32_t kind,      // 1=Interim, 2=Final, 3=Error, 4=State(Stopped), 5=Permission
         int32_t code,      // permission code when kind==5
         const char *text   // UTF-8 C string, valid only during callback
     );
     ```
   - 5 hàm C ABI:
     - `void *ad_stt_create(void *ctx, ad_stt_callback_t cb);`
     - `void ad_stt_destroy(void *handle);` *(tự dừng audio/task an toàn và giải phóng handle)*
     - `int32_t ad_stt_permission_status(void);` *(kiểm tra kết hợp `AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio` và `SFSpeechRecognizer authorizationStatus`)*
     - `void ad_stt_request_permissions(void *handle, uint64_t generation);` *(xin quyền Micro trước, nếu được cấp thì xin tiếp Speech Recognition; trả kết quả qua callback `kind=5`)*
     - `int32_t ad_stt_start(void *handle, uint64_t generation, const char *locale_utf8);`
     - `void ad_stt_stop(void *handle, uint64_t generation);` *(nếu `generation == 0` thì dừng bất kể generation hiện tại; hủy `recognitionTask`, gỡ tap, dừng `audioEngine`, bảo đảm không gửi thêm `Interim`/`Final` của generation đó)*
   - Quản lý thread-safety: mọi trạng thái mutable (`activeGeneration`, `finalDelivered`, `audioEngine`, `recognitionRequest`, `recognitionTask`, `tapInstalled`) được đồng bộ trên 1 serial `dispatch_queue_t` nội bộ.
   - Quy tắc `requiresOnDeviceRecognition`: chỉ bật `YES` nếu `@available(macOS 10.15, *)` **và** `recognizer.supportsOnDeviceRecognition` là `YES`; ngược lại để `NO` (tránh lỗi với `vi-VN` trên macOS 13.7.8 khi chưa tải model offline).
   - Xử lý **end-of-speech & silence**: vì `SFSpeechRecognizer` trên macOS đôi khi chậm bắn `isFinal` sau khi người dùng ngưng nói, `SFSpeechAudioBufferRecognitionRequest` bật `shouldReportPartialResults = YES`, lưu `lastTranscript`; khi `stop()` chủ động được gọi, gọi `[recognitionRequest endAudio]` hoặc nếu có `lastTranscript` thì phát `Final` **đúng 1 lần** (nhờ cờ `finalDelivered`) trước khi dọn sạch và gửi `State(Stopped)`! *(Cụ thể: trong `ad_stt_stop`, khi người dùng bấm Stop giữa chừng và đang có chữ `lastTranscript` chưa `isFinal`, phát `Final(lastTranscript)` ngay nếu chưa `finalDelivered` để người dùng không mất câu vừa nói — giống `voiceEngine.ts` trên Mobile PWA; nếu `stop` do barge-in / hủy bởi TTS / đổi session / tắt Voice thì cờ `discardOnStop` bỏ chữ dở.)*
     - Thêm tham số `bool discard_result` vào `ad_stt_stop(void *handle, uint64_t generation, int32_t discard_result)` để tách rạch ròi **Dừng & chốt câu** vs **Hủy bỏ**!
   - Guard `finalDelivered` + `activeGeneration`: tránh lỗi double-final và rò rỉ callback trễ.
   - Bảo vệ `@try / @catch` toàn bộ `AVAudioEngine` setup để trả `Error` UTF-8 gọn gàng thay vì crash process.
   - Vòng đời `ctx`: `ad_stt_destroy` dừng đồng bộ trên serial queue (`dispatch_sync`) rồi mới trả về để Rust chắc chắn không còn callback nào đang giữ `ctx` trước khi drop `Arc`.

---

### 3.2. `crates/core/src/voice/engine.rs` & `crates/core/src/voice/macos_stt.rs`

1. **Mở rộng `VoiceRuntimeEvent` (tương thích ngược các variant TTS cũ):**
   ```rust
   #[derive(Debug, Clone, Copy, PartialEq, Eq)]
   pub enum SttPermissionStatus {
       NotDetermined,
       Authorized,
       MicDenied,
       SpeechDenied,
       Restricted,
       Unavailable,
   }

   #[derive(Debug, Clone, PartialEq, Eq)]
   pub enum SttEvent {
       PermissionUpdated(SttPermissionStatus),
       ListeningChanged(bool),
       Interim { generation: u64, text: String },
       Final { generation: u64, text: String },
       Error { generation: u64, message: String },
   }
   ```
   Thêm các variant mới vào `VoiceRuntimeEvent`:
   - `SttPermission(SttPermissionStatus)`
   - `SttStarted { generation: u64 }`
   - `SttInterim { generation: u64, text: String }`
   - `SttFinal { generation: u64, text: String }`
   - `SttStopped { generation: u64 }`
   - `SttError { generation: u64, message: String }`

2. **Mở rộng `DesktopSttBackend`:**
   ```rust
   pub type SttEventSink = Arc<dyn Fn(SttEvent) + Send + Sync>;

   pub trait DesktopSttBackend: Send + Sync {
       fn is_supported(&self) -> bool;
       fn permission_status(&self) -> SttPermissionStatus;
       fn set_event_sink(&self, sink: SttEventSink);
       fn request_permissions(&self);
       fn start(&self, generation: u64, lang: VoiceLang) -> Result<(), String>;
       fn stop(&self, discard_result: bool);
   }
   ```
   - `NoopSttBackend` implement đầy đủ (`is_supported() -> false`, `permission_status() -> Unavailable`).
   - `MacOsSpeechSttBackend` trong `crates/core/src/voice/macos_stt.rs` (export `default_desktop_stt_backend() -> Arc<dyn DesktopSttBackend>` trả `MacOsSpeechSttBackend` trên `macOS`, `NoopSttBackend` trên OS khác).
   - Bên trong `MacOsSpeechSttBackend`:
     - Bọc raw handle + `Arc<Mutex<Option<SttEventSink>>>` trong `Arc<CallbackState>` được truyền qua `Arc::into_raw` tới `ad_stt_create`.
     - Trong `extern "C" fn stt_trampoline(...)`, dùng `std::panic::catch_unwind` + mượn `&CallbackState` (không take ownership!) và chuyển C string bằng `CStr::from_ptr(...).to_string_lossy()`.
     - Trong `Drop` của `MacOsSpeechSttBackend`, gọi `ad_stt_destroy(handle)` (đồng bộ `dispatch_sync` nên đảm bảo mọi callback đã kết thúc), sau đó mới thu hồi `Arc::from_raw(ctx)`.

3. **Tích hợp trong `DesktopVoiceRuntime`:**
   - Giữ `DesktopVoiceRuntime::new(backend)` gọi `Self::with_stt(backend, Arc::new(NoopSttBackend))` để 100% test cũ không đổi.
   - Thêm `DesktopVoiceRuntime::with_stt(tts_backend, stt_backend)` gắn sink bắn `VoiceRuntimeEvent::Stt*` chung vào `event_tx`.
   - Thêm method trên `DesktopVoiceRuntime`:
     - `stt_supported(&self) -> bool`
     - `stt_permission_status(&self) -> SttPermissionStatus`
     - `request_stt_permissions(&self)`
     - `start_listening(&self, lang: VoiceLang) -> Result<u64, String>`:
       - **Barge-in:** tự gọi `self.stop_speaking()` trước khi gọi `stt_backend.start(gen, lang)`.
       - Tăng `stt_generation: u64` đơn điệu (`wrapping_add` hoặc `saturating_add`).
       - Nếu `stt_backend.start` trả `Err`, không emit `SttStarted`.
     - `stop_listening(&self, discard_result: bool)` gọi `stt_backend.stop(discard_result)`.
     - **Echo prevention:** trong `DesktopVoiceRuntime::enqueue(...)`, tự gọi `self.stt_backend.stop(true)` (hủy bỏ câu nghe dở để không thu ngược tiếng loa!) trước khi đẩy TTS.
     - Trong `Drop`, gọi `self.stt_backend.stop(true)` cùng với shutdown TTS worker.
   - *(Lưu ý testability: unit test dùng `FakeTtsBackend` + `FakeSttBackend` để kiểm tra barge-in, echo prevention, generation đơn điệu, error path, và `Drop` cleanup.)*

---

### 3.3. Nhúng `Info.plist` TCC (`crates/app/assets/Info.plist` & `crates/app/build.rs`)

1. **`crates/app/assets/Info.plist`:**
   ```xml
   <?xml version="1.0" encoding="UTF-8"?>
   <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
   <plist version="1.0">
   <dict>
       <key>CFBundleIdentifier</key>
       <string>com.agentdesk.desktop</string>
       <key>CFBundleName</key>
       <string>Agent Desk</string>
       <key>CFBundleDisplayName</key>
       <string>Agent Desk</string>
       <key>CFBundlePackageType</key>
       <string>APPL</string>
       <key>CFBundleShortVersionString</key>
       <string>0.1.0</string>
       <key>CFBundleVersion</key>
       <string>1</string>
       <key>NSMicrophoneUsageDescription</key>
       <string>Agent Desk uses your microphone for voice dictation and hands-free approval commands.</string>
       <key>NSSpeechRecognitionUsageDescription</key>
       <string>Agent Desk uses Apple Speech Recognition to transcribe your voice into prompts and commands.</string>
   </dict>
   </plist>
   ```
2. **`crates/app/build.rs`:**
   - Khi `CARGO_CFG_TARGET_OS == "macos"`:
     - `cargo:rerun-if-changed=assets/Info.plist`
     - `cargo:rerun-if-changed=build.rs`
     - Tính đường dẫn tuyệt đối tới `assets/Info.plist` và emit:
       `cargo:rustc-link-arg-bin=agent-desk=-Wl,-sectcreate,__TEXT,__info_plist,<abs_path>`
     - *(Không dùng `rustc-link-arg` toàn crate để tránh ảnh hưởng unit test binary nếu không cần; kiểm tra thực tế bằng `otool -s __TEXT __info_plist target/debug/agent-desk`.)*

---

### 3.4. Pure State & Dispatch trên Desktop (`crates/app/src/voice_state.rs` & `crates/app/src/voice_dispatch.rs`)

1. **Mở rộng `DesktopVoiceState` (`crates/app/src/voice_state.rs`):**
   - Thêm các field:
     - `pub stt_supported: bool`
     - `pub stt_permission: SttPermissionStatus`
     - `pub listening: bool`
     - `pub listening_generation: Option<u64>`
     - `pub interim_transcript: String`
     - `pub auto_listen_armed: bool` *(bật sau TTS xác nhận `"say send or next"`, hoặc sau completion khi `input_mode == AutoListen`)*
     - `pub auto_listen_timer_seq: u64` *(token hủy timer 400ms echo-guard)*
     - `pub stt_origin: Option<VoiceSttOrigin>` (`Chat`, `Subagent`, `NewSession`)
   - Helper thuần:
     - `begin_listening(&mut self, gen: u64, origin: VoiceSttOrigin)` (hủy `auto_listen_armed`, bump `auto_listen_timer_seq`, xóa `interim_transcript`, đặt `listening = true`, `speaking = false`).
     - `update_interim(&mut self, gen: u64, text: String) -> bool` (chỉ nhận nếu `listening_generation == Some(gen)`).
     - `finish_listening(&mut self, gen: u64) -> Option<VoiceSttOrigin>` (lọc đúng generation).
     - `arm_auto_listen_for_next_tts(&mut self)` / `consume_auto_listen_on_tts_finished(&mut self, completed: bool, active_target: Option<&VoiceTarget>) -> Option<u64>` (chỉ trả `Some(timer_seq)` nếu `settings.enabled && settings.input_mode == AutoListen && completed && active_target.is_some()` hoặc `auto_listen_armed` được yêu cầu rõ ràng bởi confirmation; và bump `auto_listen_timer_seq`!).
     - `cancel_pending_auto_listen(&mut self)` (bump `auto_listen_timer_seq`, xóa `auto_listen_armed`).
     - `should_auto_listen_after_completion(&self) -> bool`.
     - `stt_status_label(&self) -> &'static str` và `stt_permission_help_text(&self) -> Option<&'static str>` (English copy cho Settings/VoiceSettings).

2. **Tạo `crates/app/src/voice_dispatch.rs` (pure Rust, test 100% không cần GPU):**
   - Port 1-to-1 từ `web/src/lib/voiceDispatch.ts`:
     - `pub const MULTI_PERMISSION_VOICE_HINT: &str = "Multiple requests are waiting — please click directly to avoid approving the wrong one.";`
     - `pub fn append_transcript_to_prompt(current: &str, transcript: &str) -> String`
     - `pub enum DesktopVoiceAction`:
       - `StopSpeaking`
       - `Replay`
       - `SetStatusHint(String)`
       - `DecidePermission { permission_id: String, allow: bool, confirmation: String }`
       - `ToggleQuestionOption { permission_id: String, option: String, confirmation: String, auto_listen_after: bool }`
       - `AdvanceQuestionWithOption { permission_id: String, option: String, already_selected: bool, confirmation: String }`
       - `SubmitQuestionWithOption { permission_id: String, option: String, already_selected: bool, confirmation: String }`
       - `SetQuestionCustomText { permission_id: String, text: String, confirmation: String, auto_listen_after: bool }`
       - `AdvanceQuestionWithCustomText { permission_id: String, text: String, confirmation: String }`
       - `SubmitQuestionWithCustomText { permission_id: String, text: String, confirmation: String }`
       - `SubmitQuestion { permission_id: String, confirmation: String }`
       - `AdvanceQuestion { permission_id: String }`
       - `DictatePrompt { text: String, auto_send: bool }`
     - `pub fn plan_voice_transcript_dispatch(transcript: &str, settings: &VoiceSettings, inline_permissions: &[PendingPermissionInfo], question_drafts: &HashMap<String, QuestionWizardDraft>, allow_dictation: bool) -> Vec<DesktopVoiceAction>`
   - Giữ đúng an toàn của `web/src/lib/voiceDispatch.ts`:
     - Khi `origin == NewSession`: **bỏ qua command & `auto_send`**, luôn chỉ `DictatePrompt { text, auto_send: false }`!
     - Khi `!settings.voice_commands`: dictating thẳng vào composer (nếu `allow_dictation`) hoặc báo hint bật Voice Commands (nếu ở Subagent view không có composer).
     - Khi `inline_permissions.len() > 1` và transcript là command: trả `SetStatusHint(MULTI_PERMISSION_VOICE_HINT)`.
     - Single-select + `auto_send == true`: chọn và tự tiến bước (hoặc gửi nếu bước cuối).
     - Multi-select hoặc `auto_send == false`: bật/tắt phương án hoặc điền custom answer, đọc confirmation có `wait_for_confirm = true`, và đặt `auto_listen_after = true`!
     - Đổi bước `QuestionWizard` sẽ gọi `plan_question_step_speech` để đọc câu hỏi kế.

---

### 3.5. Kết nối UI & Event Loop trên Desktop GPUI (`voice_view.rs`, `remote_access_view.rs`, `view.rs`, `chat_view.rs`, `state.rs`)

1. **Khởi tạo (`crates/app/src/view.rs`):**
   - Khởi tạo `DesktopVoiceRuntime::with_stt(Arc::new(MacOsSayBackend::new()), default_desktop_stt_backend())`.
   - Khởi tạo `state.voice.stt_supported = voice_runtime.stt_supported()` và `state.voice.stt_permission = voice_runtime.stt_permission_status()`.
   - Tắt `Voice` hoặc đổi target (`handle_voice_target_changed`) tự gọi `stop_listening(true)` + `cancel_pending_auto_listen()`.

2. **Xử lý `VoiceRuntimeEvent::Stt*` (`crates/app/src/voice_view.rs`):**
   - `SttPermission(status)`: cập nhật `state.voice.stt_permission`; nếu user vừa bấm Mic khi `NotDetermined` và giờ chuyển `Authorized`, tự mở luôn lần nghe đó! Nếu bị từ chối, hiện hướng dẫn rõ (`System Settings → Privacy & Security → Microphone / Speech Recognition`).
   - `SttStarted { generation }`: đồng bộ `state.voice.listening = true`, `interim_transcript = ""`, `speaking = false`.
   - `SttInterim { generation, text }`: cập nhật `interim_transcript` nếu khớp generation (live preview trong `VoiceStatusStrip`).
   - `SttFinal { generation, text }`: chỉ xử lý 1 lần theo generation; gọi `handle_voice_final_transcript(origin, text, window, cx)`:
     - Nếu `origin == NewSession`: append vào `new_session_prompt_input` (`sync` + `cx.notify()`), không bao giờ tự gửi.
     - Nếu `origin == Chat` hoặc `Subagent`: thu thập `inline_permissions` đúng của target đang focus (hỗ trợ cả Split Panes!), chạy `plan_voice_transcript_dispatch(...)` và thực thi từng `DesktopVoiceAction` bằng các handler sẵn có của `AgentDeskView` (`decide_permission`, `toggle_question_option`, `set_question_custom_text`, `step_question`, `submit_question_answers`, `append_and_optionally_submit_composer`).
   - `SttStopped { generation }`: reset `listening` nếu khớp generation.
   - `SttError { generation, message }`: reset `listening`, hiện `status_hint`.
   - Khi `SpeechFinished { completed: true }`: gọi `consume_auto_listen_on_tts_finished(...)`; nếu trả `Some(timer_seq)`, spawn `cx.background_executor().timer(Duration::from_millis(400))` — khi tỉnh dậy kiểm tra `view.state.voice.auto_listen_timer_seq == timer_seq && enabled && !speaking && !listening` rồi mới tự gọi `start_listening`!

3. **Các điểm chạm UI (giữ phong cách English + `ThemeTokens` + `motion.rs` hiện tại):**
   - **`VoiceStatusStrip` (`voice_view.rs`):** hỗ trợ hiển thị `Listening...` (chấm pulse đỏ/accent + `interim_transcript` cắt gọn) + nút `Stop` (gọi `stop_listening(false)` để **chốt câu đang nói**) và nút `Cancel` nhỏ (hoặc click `Stop` chốt câu nếu có text, còn `Esc` hủy bỏ? Thực tế như Mobile PWA: nút `Stop` chốt câu để gửi/xử lý lệnh, bấm `Mute/Off` hoặc đổi phiên sẽ hủy bỏ).
   - **Chat Composer (`view.rs`):** thêm nút icon **Mic** ngay cạnh nút Send/Attach khi `voice.settings.enabled && voice.stt_supported`. Khi đang nghe ở `Chat`, icon chuyển trạng thái active đỏ/accent + bấm lần nữa để `stop_listening(false)` (chốt câu).
   - **Subagent footer (`chat_view.rs` / `view.rs`):** thêm nút **Mic** gọn khi `voice.settings.enabled && voice.stt_supported && (subagent_inline_permissions.len() == 1 || speaking)` (đồng nhất `SubagentDetail.tsx`).
   - **New Session modal (`view.rs`):** thêm nút **Mic** nhỏ `Dictate` cạnh nhãn prompt khi `voice.settings.enabled && voice.stt_supported`. Đóng New Session modal tự gọi `stop_listening(true)` nếu `stt_origin == Some(NewSession)`.
   - **Settings (`remote_access_view.rs` `append_voice_tab` & `voice_view.rs` `ActiveModal::VoiceSettings`):** gỡ banner `"arrives in Stage 5D-2"`, thay bằng dòng trạng thái TCC thực tế (`Ready`, `Permission needed`, `Microphone denied`, `Speech recognition denied`, `Restricted`, `Unavailable`) + nút `Request Permission` / `Recheck` + hướng dẫn System Settings khi bị chặn.
   - **Spotlight (`Cmd+K`):** thêm `SpotlightActionKind::ToggleVoiceListening` (`"Voice: Start / Stop Listening"`), giữ nguyên 4 lệnh Voice 5D-1 cũ.
   - **Phím tắt `Escape`:** khi đang `listening` và không có modal/popover khác chặn IME, nhấn `Escape` hủy nghe (`stop_listening(true)`). *(Không nuốt `Escape` khi đang gõ IME.)*

---

## 4. Các trường hợp biên & Xử lý lỗi

- **Không có micro / rút micro giữa chừng:** `AVAudioEngine` format 0 Hz hoặc throw `NSException` → bắt bằng `@try/@catch`, emit `SttError` gọn gàng, không crash app.
- **Chưa cấp quyền hoặc bị từ chối:** bấm Mic khi `NotDetermined` → gọi `request_permissions()` và ghi nhận `pending_start_origin` để tự bắt đầu nghe ngay khi người dùng bấm Allow; nếu `MicDenied` / `SpeechDenied` → hiện hint rõ kèm tên mục trong macOS System Settings.
- **Giọng `vi-VN` không hỗ trợ on-device trên macOS 13.7.8:** `recognizer.supportsOnDeviceRecognition == NO` → để `requiresOnDeviceRecognition = NO`, fallback bình thường sang Apple speech recognition service; nếu mất mạng thì báo `SttError` rõ ràng.
- **Chuyển ngôn ngữ (`vi-VN` ↔ `en-US`) khi đang nghe:** hủy phiên nghe hiện tại và báo/khởi động lại theo ngôn ngữ mới.
- **Bấm Mic liên tục / double-tap:** generation counter đảm bảo task cũ bị hủy hoàn toàn và không emit `SttFinal` trùng.
- **Đóng Split Pane / đóng cửa sổ / thoát app:** `Drop` của `MacOsSpeechSttBackend` gọi `ad_stt_destroy` (`dispatch_sync`) dọn sạch `AVAudioEngine` + `recognitionTask` trước khi thu hồi `Arc::from_raw`.

---

## 5. Cổng kiểm tra (Verification Gate)

1. **Unit tests (không cần micro thật):**
   - `crates/core`: test `DesktopVoiceRuntime::with_stt` + `FakeSttBackend` (barge-in dừng TTS trước khi nghe, echo prevention hủy STT khi enqueue TTS, generation đơn điệu, error path, `Drop` cleanup) + test C ABI safe wrapper compile trên macOS.
   - `crates/app`: test `voice_dispatch.rs` (đầy đủ 10+ nhánh như `web/tests/voiceDispatch.test.ts`: `stop_speaking`, `replay`, `ambiguous_permission`, `approve`, `deny`, `select_option` single+autoSend / multi / last step, `custom_answer`, `submit_question`, `dictate_prompt`, `NewSession` force no auto-send) và `voice_state.rs` (generation filtering, `auto_listen` arm/consume/cancel timer seq, target-change cancel, permission status labels).
2. **Kiểm tra toolchain chuẩn (`AGENTS.md` §4):**
   - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check`
   - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings`
   - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace` *(chạy sandboxed trước; `BypassSandbox: true` nếu sandbox chặn 7 test socket localhost)*
   - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk`
3. **Kiểm tra nhúng TCC `Info.plist` & không thêm dependency:**
   - `otool -s __TEXT __info_plist target/debug/agent-desk` chứa `NSMicrophoneUsageDescription` và `NSSpeechRecognitionUsageDescription`.
   - `git diff --stat main..HEAD -- Cargo.toml Cargo.lock crates/core/Cargo.toml crates/server/Cargo.toml crates/app/Cargo.toml web/package.json web/package-lock.json` **rỗng**.
4. **Checklist smoke test tay (sau khi build xong):**
   - Mở `agent-desk`, bật Voice trong Settings → kiểm tra trạng thái TCC và bấm `Request Permission`.
   - Test Mic ở Chat Composer (`vi-VN` & `en-US`), kiểm tra chữ *interim* trong `VoiceStatusStrip` và `autoSend` bật/tắt.
   - Test barge-in (đang đọc TTS bấm Mic → dừng đọc ngay) và echo-guard (`auto_listen` đợi 400ms sau khi đọc xong).
   - Test Mic ở Subagent footer và New Session (chỉ nối text, không tự tạo phiên).
   - Test lệnh thoại duyệt `PermissionCard` (`approve` / `skip` / `duyệt`) và `QuestionWizardCard` (`choose 1`, `recommended`, `send`), và xác nhận chặn khi có >= 2 thẻ chờ duyệt.
   - Test `Spotlight Cmd+K` → `Voice: Start / Stop Listening` và phím `Escape` hủy nghe.
