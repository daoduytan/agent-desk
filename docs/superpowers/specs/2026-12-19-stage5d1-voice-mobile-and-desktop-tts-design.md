# Thiết kế Chặng 5D-1 — Điều khiển giọng nói (Voice): Mobile PWA đầy đủ & Desktop TTS

- **Ngày:** 2026-12-19
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu:** `../agent-manager` (`docs/superpowers/specs/2026-11-27-voice-chat-design.md`, `web/src/lib/voiceSettings.ts`, `voiceSanitizer.ts`, `voiceCommands.ts`, `voiceEngine.ts`, `voiceDispatch.ts`, `useVoiceRuntime.tsx`, `web/src/components/VoiceSettingsPanel.tsx`, `VoiceSettingsModal.tsx`, `VoiceStatusStrip.tsx`) — chỉ đọc đối chiếu, tuyệt đối không chỉnh sửa.
- **Phạm vi:** Nhịp **5D-1** trong lộ trình Voice 2 nhịp (**5D-1** & **5D-2**):
  - **Mobile PWA (`web/`):** Hoàn thiện 100% Voice 2 chiều (TTS + STT + lệnh thoại + Voice Settings + Screen Wake Lock + tối ưu iOS Safari PWA) ngang bản Go mới nhất, nối trực tiếp vào luồng sự kiện WebSocket realtime (`WsServerMessage`) của `agent-desk` và hỗ trợ đủ 6 coding agent.
  - **Lõi Voice dùng chung (`crates/core/src/voice/`):** Toàn bộ model/settings/persistence (`state.db`), bộ lọc văn bản đọc (`sanitize_for_speech`, chia chunk, template song ngữ `vi-VN`/`en-US`), parser lệnh thoại (`parse_voice_command`), hàng đợi ưu tiên & chống đọc trùng, backend macOS `/usr/bin/say` sau trait `DesktopTtsBackend`, và ranh giới trait `DesktopSttBackend` (`NoopSttBackend` ở 5D-1) sẵn sàng cho 5D-2.
  - **Desktop GPUI (`crates/app`):** Đầy đủ UI Voice (modal Voice Settings, nút bật/tắt nhanh & mở cài đặt ở Chat/Subagent/Sidebar, Voice Status Strip, nút loa đọc/dừng trên từng tin nhắn assistant, lệnh Spotlight `Cmd+K`) và luồng tự đọc thông báo TTS qua `/usr/bin/say` tôn trọng Split Panes.
  - **Nhịp kế tiếp 5D-2 (nằm ngoài phạm vi triển khai đợt này):** Tích hợp macOS `Speech.framework` (`SFSpeechRecognizer` + `AVAudioEngine`) qua cầu Objective-C gọn nhẹ + nhúng `__TEXT,__info_plist` (TCC `NSMicrophoneUsageDescription` & `NSSpeechRecognitionUsageDescription`) vào binary `agent-desk` để bật nút Mic, chữ tạm thời (interim), lệnh thoại & `auto_listen` trực tiếp trên Desktop GPUI.

---

## 1. Mục tiêu & Lý do (Intent & Why)

Người dùng muốn chức năng **Điều khiển giọng nói (Voice)** hoạt động tương đương bản Go (`agent-manager`) trên **cả Desktop GPUI (macOS) và Mobile PWA (đặc biệt iOS Safari PWA)**:
- Nghe thông báo đã lọc bỏ code khi agent hoàn tất lượt trả lời (3 mức độ: chỉ báo xong / tóm tắt / đầy đủ), gặp lỗi, cần duyệt lệnh (`PermissionCard`), hoặc đặt câu hỏi (`QuestionWizardCard`), có kèm tên dự án và gom số lượng phiên hoàn tất khi đang ở ngoài màn hình chat.
- Đọc lại thông báo gần nhất hoặc bấm loa đọc từng tin nhắn assistant bất kỳ.
- Trên Mobile PWA (và sẵn sàng nối lên Desktop ở 5D-2): nói prompt ở Chat / New Session, dùng lệnh thoại ngắn (`duyệt` / `1`, `bỏ qua` / `2`, `chọn 1..N`, `chọn đề xuất`, `gửi`, `tiếp theo`, `đọc lại`, `dừng đọc`) song song với toàn bộ nút chạm có sẵn.

Ràng buộc kiến trúc của nhịp 5D-1 theo `AGENTS.md`:
- **0 dependency mới** trong `Cargo.toml` và `web/package.json`.
- **0 endpoint HTTP/WebSocket mới** trong `crates/server` (chỉ tự động nhúng lại `web/dist/` qua `rust-embed`).
- **Không ghi vào `~/.agent-manager/hub.db`**; cài đặt Desktop ghi riêng vào `~/.agent-desk/state.db`.
- **Giữ nguyên ranh giới một hướng:** logic Voice thuần nằm ở `crates/core/src/voice/` (không phụ thuộc `gpui` hay HTTP framework).

---

## 2. Các hướng tiếp cận đã cân nhắc (Approaches)

| Hướng tiếp cận | Cách xây dựng | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1 — Dual Native trọn gói** | Mobile Web Speech API + Desktop `/usr/bin/say` TTS + macOS `Speech.framework` STT (cầu Objective-C + nhúng `Info.plist` TCC) trong cùng 1 chặng. | **Ưu:** 100% miễn phí, 0 cài đặt ngoài, có chữ hiện trực tiếp khi nói trên cả 2 nền tảng ngay trong 1 lượt. **Nhược:** Phạm vi 1 chặng lớn, gộp chung rủi ro quyền Micro/Speech TCC trên macOS 13.7 với phần web. |
| **Cách 2 — Dual Native tách 2 nhịp nhỏ (5D-1 & 5D-2)** *(Đã chọn)* | Giữ nguyên kiến trúc Dual Native của Cách 1 nhưng chia 2 nhịp: **5D-1** làm xong lõi `crates/core/src/voice`, toàn bộ Voice 2 chiều trên Mobile PWA, và Desktop GPUI TTS + toàn bộ UI Voice. **5D-2** gắn tiếp module macOS `Speech.framework` STT và nhúng `Info.plist` TCC. | **Ưu:** Khớp nhịp đi chắc theo từng chặng của dự án (như 4C-1/4C-2, 4D-1/4D-2), tách riêng rủi ro TCC macOS sang nhịp 2; 5D-1 kiểm thử sạch, dùng được ngay và không phải viết lại code khi lên 5D-2. **Nhược:** Cần xong cả 2 nhịp mới có nút Mic & lệnh thoại trực tiếp trên cửa sổ Desktop. |
| **Cách 3 — Mobile Web Speech API + Desktop `say` & `whisper.cpp` offline** | Mobile dùng Web Speech API; Desktop thu âm micro + giải mã cục bộ bằng `whisper.cpp`. | **Ưu:** Nhận diện hỗn hợp Việt–Anh tốt nhất, chạy offline. **Nhược:** Phải tải model 500MB–1.5GB, kéo phụ thuộc C++/audio lớn, trễ 1–2s sau khi nói xong và không có interim text. |

**Lựa chọn của bạn:** **Cách 2** — giữ cùng đích Dual Native miễn phí, không cài thêm công cụ ngoài, cô lập rủi ro quyền TCC macOS 13.7 sang 5D-2 và ra sản phẩm sạch ngay từ 5D-1.

---

## 3. Goals, Non-Goals & Anti-Goals

### Goals
- **`crates/core/src/voice/` & `crates/core/src/settings_store.rs`:**
  - Schema `VoiceSettings` 11 trường + `VoiceSettingsPatch` + chuẩn hóa/lưu trữ qua `SettingsStore` trong `state.db`.
  - Bộ lọc văn bản `sanitize_for_speech` (lọc fenced code, bảng, URL, đường dẫn dài, thẻ HTML, giữ `snake_case`), khử chuỗi lệnh nhúng `[[`/`]]` của macOS `say`, chia chunk `<= 180` ký tự, và đầy đủ template song ngữ `vi-VN` / `en-US` (có `completionVerbosity` và tên dự án).
  - Parser lệnh thoại `parse_voice_command` thuần Rust (bỏ dấu NFC/NFD + `đ`/`Đ`, hỗ trợ Việt/Anh/phím tắt số `1`/`2`, multi-permission guard) sẵn sàng cho 5D-2.
  - `DesktopVoiceRuntime` chạy worker thread riêng (không chặn UI thread), hàng đợi ưu tiên tối đa 5 mục (`High` preempt `Normal`), trait `DesktopTtsBackend` kèm `MacOsSayBackend` (`/usr/bin/say -r <wpm> [-v <voice>] -f -`), và trait `DesktopSttBackend` kèm `NoopSttBackend` làm ranh giới ghép nối cho 5D-2.
- **`web/` (Mobile PWA — Đủ 2 chiều TTS + STT ngang bản Go):**
  - Toàn bộ module thuần trong `web/src/lib/` (`voiceSettings.ts`, `voiceSanitizer.ts`, `voiceCommands.ts`, `voiceEngine.ts`, `voiceDispatch.ts`, `voiceEvents.ts`) có unit test chạy qua `node --experimental-strip-types --test`.
  - `VoiceRuntimeProvider` + `useVoiceRuntime()` quản lý 1 `voiceEngine` duy nhất xuyên suốt route, tối ưu iOS Safari PWA (first-tap audio unlock, chunking + watchdog, echo prevention, barge-in, `visibilitychange`, Screen Wake Lock).
  - Giao diện Tiếng Việt đầy đủ: `VoiceSettingsPanel` (trong `SettingsSheet`), `VoiceSettingsModal` (mở nhanh từ Chat/Subagent), `VoiceStatusStrip` (trong Chat/Subagent và pill toàn cục ngoài màn hình chat), nút bật/tắt nhanh + Cài đặt Voice, nút Mic ở `SessionDetail` / `SubagentDetail` / `NewSessionSheet`, nút loa `Đọc` / `Dừng` trên từng tin nhắn assistant.
  - Nối sự kiện realtime WS (`applyAcpEvent`) + diff snapshot (`loadState`) cho đủ 6 coding agent, subagents, và hooks.
- **`crates/app` (Desktop GPUI — Full TTS & Voice UI):**
  - State thuần `DesktopVoiceState` trong `crates/app/src/voice_state.rs` (unit test không cần GPU).
  - UI trong `crates/app/src/voice_view.rs`: `ActiveModal::VoiceSettings`, nút bật/tắt nhanh & Cài đặt ở Chat Header / Subagent Header / Sidebar footer, Voice Status Strip (kèm `Dừng đọc`, `Đọc lại`), nút loa `Đọc` / `Dừng` ở header mỗi tin nhắn assistant, 4 lệnh Spotlight `Cmd+K`.
  - Kết nối `DesktopVoiceRuntime` (`MacOsSayBackend`) vào `crates/app/src/view.rs`, tôn trọng Split Panes và vòng đời app.

### Non-Goals (5D-1)
- Chưa triển khai Desktop STT (`SFSpeechRecognizer`, `AVAudioEngine`, cầu Objective-C, nhúng `__TEXT,__info_plist` TCC) — để sang **5D-2**.
- Không thêm crate Rust hay package npm mới.
- Không thay đổi REST API hay schema `WsServerMessage` của `crates/server`.
- Không có wake word, không ghi/lưu file âm thanh, không chạy mic/TTS khi iOS Safari PWA bị nền hoặc khóa màn hình (Web Push tiếp tục là kênh thông báo màn hình khóa).
- Không hỗ trợ lệnh thoại điều hướng toàn app (chuyển project, tab, workflow, PR, extensions).

### Anti-Goals (Các chế độ lỗi cần chặn tuyệt đối)
- **Đọc mã nguồn thô:** không đọc fenced code block (```` ``` ```` / `~~~`), bảng markdown, đường kẻ ngang, URL `http(s)://`, hay đường dẫn tuyệt đối dài.
- **Đọc lặp 2 lần:** khi cả sự kiện realtime (`turnCompleted` / `permissionRequested`) lẫn `loadState()` / `reload_workspace` cùng về, mỗi lượt hoàn tất/quyền/lỗi chỉ được đọc đúng 1 lần.
- **Đọc thông báo cũ khi khởi động:** không đọc các phiên/permission đã tồn tại lúc mới mở app, reload trang, hoặc nhận `WsServerMessage::Hello` lần đầu (`initialized` guard).
- **Đọc hoàn tất/lỗi khi người dùng chủ động hủy:** bỏ qua `TurnCompleted { cancelled: true }`.
- **Vòng lặp vọng âm (echo loop) trên Mobile PWA:** phải hủy STT trước khi TTS phát; hủy TTS trước khi STT bắt đầu (barge-in); chờ `400ms` echo-guard sau TTS đủ điều kiện trước khi tự mở lại mic (`auto_listen`).
- **Treo `"Đang đọc..."` trên iOS Safari:** mất sự kiện `onend` không được khóa hàng đợi TTS (chia chunk `<= 180` ký tự + watchdog mỗi chunk).
- **Duyệt nhầm khi nhiều thẻ quyền cùng hiện:** khi `inlinePermissions.length > 1`, chặn toàn bộ lệnh thoại duyệt/câu hỏi và hiện gợi ý chạm trực tiếp.
- **Rò rỉ tiến trình `/usr/bin/say` trên macOS:** phải `kill()` + `wait()` khi dừng đọc, khi bị mục `High` preempt, khi tắt Voice, và trong `Drop` khi thoát app.
- **Chặn UI thread GPUI:** tuyệt đối không gọi đồng bộ `say -v ?` hoặc phát `say` trên luồng render GPUI.
- **Command injection qua `[[...]]` của macOS `say`:** khử bỏ `[[` và `]]` trước khi đẩy text vào `say -f -` qua stdin.
- **Phá vỡ UX soạn thảo hiện có:** giữ nguyên `Enter` / `Shift+Enter`, `/` SkillPicker, `@` FileMentionPicker, Quote Reply và gõ dấu Tiếng Việt (IME composition).

---

## 4. Quyết định của người dùng & Các lựa chọn thiết kế mặc định

### Đã chốt với người dùng
- Triển khai theo **Cách 2** (Dual Native tách **5D-1** & **5D-2**).
- Hoạt động như bản Go trên cả **Desktop GPUI** và **Mobile PWA** (5D-1 hoàn tất 100% Mobile PWA 2 chiều + lõi Rust + Desktop TTS & UI Voice; 5D-2 bổ sung Desktop STT native).
- Miễn phí 100%, không cài công cụ ngoài (như `whisper-cli`, `ffmpeg`, `sox`).

### Các lựa chọn thiết kế mặc định *(Đề xuất mặc định — mời bạn rà soát)*
1. **Lưu cài đặt độc lập theo từng thiết bị (Per-device settings):**
   - Mobile PWA lưu `localStorage` tại key `agent_desk_voice_settings_v1` (có fallback đọc một chiều từ `agent_manager_voice_settings_v1` nếu key mới chưa tồn tại).
   - Desktop lưu trong `~/.agent-desk/state.db` (`setting` bucket, key `voice_settings_v1`) qua `SettingsStore`.
   - *Lý do:* Bật Voice trên iPhone không được làm máy Mac tự phát tiếng, và mã giọng đọc (`voiceURI`) khác nhau giữa trình duyệt/iOS và macOS `say`.
2. **Ngôn ngữ giao diện & schema `VoiceSettings` (11 trường JSON camelCase đồng nhất giữa Rust và TS):**
   - Giao diện ứng dụng giữ Tiếng Việt đồng bộ với toàn bộ `agent-desk-with-rust`; lời đọc hỗ trợ song ngữ `vi-VN` (mặc định) và `en-US` (chuyển 1 chạm).

| Trường JSON | Kiểu | Mặc định | Ý nghĩa |
| :--- | :--- | :--- | :--- |
| `enabled` | `boolean` | `false` | Công tắc tổng chế độ Voice (opt-in; bật trên Mobile sẽ đồng thời mở khóa âm thanh iOS). |
| `autoSpeak` | `boolean` | `true` | Tự động đọc thông báo khi `enabled = true`. |
| `completionVerbosity` | `"short" \| "brief" \| "full"` | `"short"` | Mức độ đọc khi hoàn tất: `short` (chỉ báo xong kèm tên dự án), `brief` (~160 ký tự không kèm câu mời xem thêm), `full` (~450 ký tự có cắt ranh giới câu + câu mời xem thêm). |
| `announceScope` | `"active_chat" \| "all_sessions"` | `"all_sessions"` | `active_chat`: chỉ đọc cho phiên/subagent đang mở. `all_sessions`: ngoài màn hình chat hoặc phiên nền sẽ đọc gọn số phiên hoàn tất theo tên dự án; vẫn đọc thông báo quyền/lỗi kèm tên dự án. |
| `inputMode` | `"tap_to_talk" \| "auto_listen"` | `"tap_to_talk"` | Cách bật micro trên Mobile (trên Desktop 5D-1 lưu sẵn và ghi chú kích hoạt ở 5D-2). |
| `autoSend` | `boolean` | `false` | Tắt để xem/sửa chữ trước khi gửi; bật để tự gửi prompt chat và tự chuyển/gửi câu hỏi single-select. |
| `voiceCommands` | `boolean` | `true` | Bật lệnh thoại ngắn khi chỉ có đúng 1 thẻ quyền hoặc câu hỏi. |
| `lang` | `"vi-VN" \| "en-US"` | `"vi-VN"` | Ngôn ngữ nhận diện, ưu tiên giọng đọc và template lời đọc. |
| `voiceURI` | `string` | `""` | ID giọng cụ thể; rỗng = tự chọn giọng tự nhiên tốt nhất theo `lang`. |
| `rate` | `number` | `1.05` | Tốc độ đọc `[0.8, 1.5]` bước `0.05`. Quy đổi sang macOS `say -r`: `round(175.0 * rate)` → `140..=263` WPM. |
| `keepScreenAwake` | `boolean` | `true` | Bật Screen Wake Lock trên Mobile PWA khi đang mở Chat/Subagent ở chế độ Voice; trên Desktop **không** tự thay đổi công tắc `caffeinate` toàn hệ thống hiện có. |

3. **Chấm điểm chọn giọng tự động trên macOS `say`:**
   - Khi `voiceURI == ""`, chấm điểm ưu tiên giọng tự nhiên:
     - `vi-VN`: ưu tiên `Linh`, cộng điểm `Enhanced` / `Premium`.
     - `en-US`: ưu tiên `Samantha`, `Ava`, `Allison`, `Alex`, `Nicky`, cộng điểm `Enhanced` / `Premium`.
   - Hạ điểm mạnh các giọng hiệu ứng (`Albert`, `Bad News`, `Bahh`, `Bells`, `Boing`, `Bubbles`, `Cellos`, `Good News`, `Jester`, `Junior`, `Kathy`, `Organ`, `Ralph`, `Superstar`, `Trinoids`, `Whisper`, `Wobble`, `Zarvox`) để không bao giờ mặc định đọc bằng giọng lạ.
4. **Quy tắc Split Panes trên Desktop:**
   - Phiên đang mở (active target) được xác định qua helper `resolve_active_voice_target(state) -> Option<VoiceTarget>` *(Đề xuất mặc định)*:
     - Khi đang ở chế độ **Split Workspace**, đọc trực tiếp `focused_leaf().target` của `SplitWorkspaceLayout` (không dùng `focused_session_id()` vì hàm đó gộp `Subagent` về `parent_session_id`, và `state` không có sẵn hàm `active_session_id()`). Nếu pane đang focus là `SplitLeafTarget::Subagent { parent_session_id, subagent_id }` thì active target là đúng subagent đó; nếu là `SplitLeafTarget::Session { session_id }` thì active target là phiên đó.
     - Khi không ở chế độ Split, dựa vào `state.chat_view_mode` và `state.selected_session_id` (`Chat` → `Session(selected_session_id)`, `Subagent { parent_session_id, subagent_id }` → `Subagent`).
   - Khi ở chế độ khác (`Diff`, `Workflows`, `PullRequests`, `Extensions`) hoặc sự kiện thuộc target khác active target:
     - `announceScope == ActiveChat`: bỏ qua; và khi chuyển/cycle focus sang pane có `VoiceTarget` khác (`handle_focus_split_pane` / `handle_cycle_split_pane`), dừng câu đang đọc dở (đồng nhất với đổi phiên ở single-pane).
     - `announceScope == AllSessions`: hoàn tất gom thành thông báo số lượng theo dự án (`build_completion_count_announcement`); quyền/câu hỏi và lỗi vẫn đọc kèm tên dự án.
5. **Quy tắc bắt sự kiện chống đọc lặp & chặn đọc khi hủy (`cancelled: true`) *(Đề xuất mặc định)*:**
   - Vì `Session` hiện không có trường `lastAssistantStepIndex` và `updatedAt` trên Mobile bị `turnCompleted` gán đồng hồ client rồi bị `loadState()` ghi đè bằng đồng hồ server, hai nguồn sự kiện (realtime vs snapshot diff) được đồng bộ theo hợp đồng **Option A — cập nhật baseline + cửa sổ chặn trùng theo target**:
     - *Mobile PWA (`web/src/App.tsx`):*
       - **Nguồn 1 (realtime WS — `applyAcpEvent`):**
         - `turnCompleted` (schema `web/src/types.ts` đã có `{ sessionId, cancelled, error }`):
           - Nếu `cancelled === true`: **không đọc**, cập nhật ngay `prevStatuses[targetKey] = "idle"` và đặt cờ `realtimeHandledTargets[targetKey]` (chỉ xóa khi có `turnStarted` mới hoặc khi snapshot xác nhận phiên đã rời trạng thái `running`/`waiting_permission`) để lần `loadState()` ngay sau đó không đọc nhầm lượt đã hủy.
           - Nếu `error`: chụp marker, cập nhật `prevStatuses[targetKey] = "error"`, đặt cờ `realtimeHandledTargets[targetKey]`, và phát sự kiện `error`.
           - Nếu hoàn tất bình thường: chụp ngay `streamingTurnsRef.current[sessionId]?.assistantText` trước khi xóa turn (fallback sang tin nhắn assistant cuối từ provider của `SessionDetail`/`SubagentDetail` hoặc `session.summary`), cập nhật `prevStatuses[targetKey] = "idle"`, đặt cờ `realtimeHandledTargets[targetKey]`, và phát sự kiện `completed` ngay lập tức (dùng sequence counter `realtimeTurnSeq` làm dedup marker để không va chạm với `updatedAt`).
         - `permissionRequested`: ghi nhận `permId` vào `prevPermissionIds` và phát sự kiện `permission` với `stepIndex = 0`.
         - `turnStarted`: xóa cờ `realtimeHandledTargets[targetKey]` và cập nhật `prevStatuses[targetKey] = "running"`.
       - **Nguồn 2 (diff state — `loadState`):** chỉ chạy sau lần tải đầu tiên (`hasInitializedRef.current === true`). Nếu `realtimeHandledTargets[targetKey]` đang bật và snapshot cho thấy phiên đã ở `idle`/`error`, bỏ qua việc phát sự kiện lặp rồi xóa cờ khi an toàn (giữ baseline mới). Chỉ phát sự kiện cho chuyển trạng thái `running`/`waiting_permission` → `idle`/`error` chưa bị realtime xử lý (phiên chạy ngoài ACP như Antigravity desktop, hook, subagent) và permission mới chưa có trong `prevPermissionIds`. Khi phiên active hoàn tất ngoài ACP mà `completionVerbosity !== "short"`, đọc tin nhắn assistant cuối từ provider của `SessionDetail`/`SubagentDetail` (hoặc gọi `getSessionMessages(..., { limit: 10 })` đúng 1 lần, fallback `session.summary`).
     - *Desktop GPUI (`crates/app`):*
       - Áp dụng cùng hợp đồng **Option A** giữa `AcpEvent::{TurnStarted, TurnCompleted { session_id, cancelled, error }, PermissionRequested}` / `ServerUiEvent::HookPermissionRequested` / đổi bước `QuestionWizardDraft` và `replace_snapshot_with_meta` (sau khi `voice_state.initialized == true`). Chụp `streaming_turns.get(&session_id).map(|t| t.assistant_text)` trước khi xóa turn; cập nhật `prev_session_statuses` & `realtime_handled_targets` đồng bộ khi `TurnCompleted` (kể cả `cancelled: true`) về trước snapshot.
     - *Bộ nhớ khử trùng phụ (FIFO tối đa 250 key):*
       - Realtime completed: `rt-completed:<targetKey>:<turnSeq>`.
       - Snapshot completed (active / background): `snap-completed:<targetKey>:<updatedAt>` / `bg-completed:<targetKey>:<updatedAt>`.
       - Permission/Question: `permission:<permId>:<stepIndex>`.
       - Error: `error:<targetKey>:<errorOrTurnSeq>`.
6. **Quy tắc lệnh thoại trên `QuestionWizardCard` & nhiều thẻ quyền (đúng bản Go):**
   - `inlinePermissions.length > 1` → trả về `ambiguous_permission`, không duyệt/chọn, hiện gợi ý chạm trực tiếp.
   - `inlinePermissions.length === 1` (thẻ duyệt lệnh): khớp từ khóa Việt (có dấu & không dấu), Anh, và số `"1"` (duyệt) / `"2"` (bỏ qua), giới hạn `<= 4` từ.
   - `inlinePermissions.length === 1` (`QuestionWizardCard`):
     - Chọn phương án: `"chọn 1"`, `"phương án 1"`, `"số 1"`, `"một..năm"`, `"option 1"`, `"chọn đề xuất"` / `"recommended"` (dựa trên `splitRecommendedOption(...).isRecommended`).
     - Single-select + `autoSend: true`: chọn phương án và tự chuyển bước kế (kèm đọc câu hỏi kế) hoặc tự gửi nếu là bước cuối.
     - Multi-select hoặc `autoSend: false`: bật/tắt phương án (hoặc điền `custom_answer`), đọc xác nhận + gợi ý nói `"gửi"` / `"tiếp theo"`, và mở lại `auto_listen` (sau `400ms`) nếu đang bật `auto_listen`.
     - Lệnh toàn cục (`<= 4` từ): `"dừng đọc"` / `"tắt tiếng"` / `"im lặng"` / `"stop speaking"` và `"đọc lại"` / `"nhắc lại"` / `"repeat"`.
     - `NewSessionSheet`: chỉ nối chữ vào ô prompt, không bao giờ tự tạo phiên.

---

## 5. Kiến trúc chi tiết từng tầng

### 5.1. `crates/core/src/voice/` & `crates/core/src/settings_store.rs`

1. **`crates/core/src/voice/mod.rs`** — export các module con `settings`, `sanitizer`, `commands`, `engine`.
2. **`crates/core/src/voice/settings.rs`**
   - Enum: `VoiceLang` (`ViVn` `"vi-VN"`, `EnUs` `"en-US"`), `VoiceInputMode` (`TapToTalk` `"tap_to_talk"`, `AutoListen` `"auto_listen"`), `VoiceAnnounceScope` (`ActiveChat` `"active_chat"`, `AllSessions` `"all_sessions"`), `VoiceCompletionVerbosity` (`Short` `"short"`, `Brief` `"brief"`, `Full` `"full"`).
   - Struct `VoiceSettings` (serde `rename_all = "camelCase"`, `#[serde(default)]` để tương thích khi thêm field ở tương lai) + `VoiceSettingsPatch`.
   - `normalize(&self) -> Self`: kẹp `rate` về `[0.8, 1.5]` (fallback `1.05` nếu `NaN`/không hữu hạn) và làm tròn 2 chữ số thập phân.
   - `rate_to_macos_wpm(rate: f32) -> u16`: `((175.0 * rate.clamp(0.8, 1.5)).round() as u16).clamp(140, 263)`.
3. **`crates/core/src/voice/sanitizer.rs`**
   - `format_project_name_for_speech(project_name: &str) -> String` (thay `- _ / \` bằng khoảng trắng, bỏ nhãn chung `"project"`, cắt gọn 40 ký tự).
   - `sanitize_for_speech(markdown: &str, max_chars: Option<usize>, lang: VoiceLang, append_more_cue: bool) -> String` (bỏ fenced code ```` ``` ````/`~~~`, bảng markdown, horizontal rules, HTML tags, chuyển image/link về nhãn, xóa URL `http(s)://`, rút gọn inline code và đường dẫn dài về basename, giữ `snake_case`, thêm dấu chấm cuối cho heading/list, cắt tại ranh giới câu kèm câu mời xem thêm trên màn hình; fallback khi chỉ chứa code).
   - `sanitize_for_macos_say(text: &str) -> String` (loại bỏ/khử `[[` và `]]` để ngăn embedded speech command của `/usr/bin/say`).
   - `split_speech_chunks(text: &str, max_chunk_chars: usize) -> Vec<String>` (mặc định `180`, tách theo câu rồi fallback ranh giới từ).
   - Template builders song ngữ `vi-VN` / `en-US`:
     - `build_completion_announcement(project_name, summary, last_assistant_text, lang, verbosity)`
     - `build_completion_count_announcement(count, lang, project_names)`
     - `build_permission_announcement(perm, step_index, project_name, lang)` (tái sử dụng `crate::questions::{is_ask_tool, parse_ask_question_items_from_json, split_recommended_option}`)
     - `build_error_announcement(summary, project_name, lang)`
     - `build_command_confirmation(kind, lang, option_number, wait_for_confirm)`
     - `test_voice_sample(lang)`
4. **`crates/core/src/voice/commands.rs`**
   - `VoiceCommandResult` enum & `parse_voice_command(transcript, inline_permissions, question_step_index)`.
   - Tái sử dụng `crate::spotlight::normalize_search_text` (bỏ dấu NFC/NFD + `đ`/`Đ` + lowercase) kết hợp loại dấu câu, giữ toàn bộ tập từ khóa và luật an toàn giống `web/src/lib/voiceCommands.ts` để 5D-2 dùng ngay.
5. **`crates/core/src/voice/engine.rs`**
   - `SystemVoiceInfo { id: String, name: String, locale: String }`
   - `SpeechPriority` (`Normal`, `High`), `SpeechRequest { id, text, priority, message_key, lang, voice_id, rate }`, `SpeakOutcome` (`Completed`, `Cancelled`).
   - `VoiceRuntimeEvent` (`VoicesLoaded(Vec<SystemVoiceInfo>)`, `SpeechStarted { id, message_key }`, `SpeechFinished { id, completed }`, `SpeechError { id, message }`).
   - Trait `DesktopTtsBackend: Send + Sync`: `list_voices(&self) -> Result<Vec<SystemVoiceInfo>, String>`, `speak(&self, text: &str, voice_id: Option<&str>, rate_wpm: u16) -> Result<SpeakOutcome, String>`, `stop(&self)`.
   - Trait ranh giới 5D-2 `DesktopSttBackend: Send + Sync` + `NoopSttBackend` (`is_supported() -> false`) để 5D-2 chỉ cần cắm `MacOsSpeechSttBackend`.
   - `MacOsSayBackend`:
     - `parse_say_voices_output(stdout: &str) -> Vec<SystemVoiceInfo>` (unit test thuần trên output thật của `say -v '?'`).
     - `select_best_voice<'a>(voices: &'a [SystemVoiceInfo], lang: VoiceLang, requested_id: &str) -> Option<&'a SystemVoiceInfo>`.
     - Khởi chạy `/usr/bin/say -r <wpm> [-v <voice>] -f -` với `stdin` piped; ghi toàn bộ text đã khử `[[`/`]]` rồi đóng `stdin`; lưu `Arc<Mutex<Option<Child>>>` để `stop()` đánh dấu cờ hủy, `kill()` + `wait()` tức thì; triển khai `Drop` đảm bảo dọn sạch tiến trình con.
   - `DesktopVoiceRuntime`:
     - Hàng đợi `VecDeque` tối đa 5 mục; `High` hủy mục `Normal` đang đọc và loại mọi mục `Normal` đang chờ (mục `High` cùng mức xếp nối tiếp).
     - Worker thread riêng chạy `backend.speak` tuần tự theo từng chunk `<= 180` ký tự, phát `VoiceRuntimeEvent` qua `std::sync::mpsc::Receiver<VoiceRuntimeEvent>`, hỗ trợ `enqueue`, `stop_speaking`, `refresh_voices`, `Drop`.
6. **`crates/core/src/settings_store.rs`**
   - Hằng `VOICE_SETTINGS_KEY = "voice_settings_v1"` trong `setting` bucket.
   - `load_voice_settings(&self) -> Result<VoiceSettings, CoreError>` (trả `VoiceSettings::default()` khi thiếu hoặc JSON lỗi, luôn gọi `normalize()`).
   - `save_voice_settings(&self, settings: &VoiceSettings) -> Result<(), CoreError>` (lưu bản đã `normalize()`).

### 5.2. `web/` (Mobile PWA — Đủ 2 chiều TTS + STT như bản Go)

#### Pure modules (`web/src/lib/` — import nội bộ dùng đuôi `.ts` tương thích `node --experimental-strip-types --test`)
1. **`web/src/lib/voiceSettings.ts`**: key mới `agent_desk_voice_settings_v1` (fallback đọc `agent_manager_voice_settings_v1`), `DEFAULT_VOICE_SETTINGS` (`lang: "vi-VN"`, `completionVerbosity: "short"`, `announceScope: "all_sessions"`, `rate: 1.05`, ...), `normalizeVoiceSettings`, `loadVoiceSettings`, `saveVoiceSettings`.
2. **`web/src/lib/voiceSanitizer.ts`**: port đầy đủ từ `agent-manager`, nhận `projectName` tường minh cho `buildPermissionAnnouncement` (vì `PendingPermissionInfo` của `agent-desk` không có trường `projectName`), dùng `splitRecommendedOption(...).isRecommended` từ `./questions.ts`.
3. **`web/src/lib/voiceCommands.ts`**: port đầy đủ từ `agent-manager` (dùng `PendingPermissionInfo` và `splitRecommendedOption(...).isRecommended`).
4. **`web/src/lib/voiceEngine.ts`**: port đầy đủ từ `agent-manager` (DI `win`/`nav`, `unlockTts()` dùng `" "` không gọi `cancel()` ngay để mở khóa `AVSpeechSynthesizer` trên iOS, chunk `<= 180`, watchdog mỗi chunk, priority queue max 5, echo prevention, barge-in, Wake Lock, thông báo lỗi Tiếng Việt).
5. **`web/src/lib/voiceDispatch.ts`**: hàm thuần `appendTranscriptToPrompt` và `dispatchVoiceTranscript` nhận snapshot thuần + callbacks (`decidePermission`, `toggleQuestionOption`, `setQuestionCustomText`, `stepQuestion`, `submitQuestionAnswers`, `onDictatePrompt`), không phụ thuộc `AppController` của bản Go.
6. **`web/src/lib/voiceEvents.ts`**: kiểu `VoiceEvent`, tracker baseline đồng bộ realtime/snapshot (`prevStatuses`, `prevPermissionIds`, `realtimeHandledTargets`, `realtimeTurnSeq`), `diffStateToVoiceEvents(...)`, và `createSeenKeyTracker(maxSize = 250)`.
7. **`web/src/lib/useVoiceRuntime.tsx`**: `VoiceRuntimeProvider` + `useVoiceRuntime()` quản lý 1 `voiceEngine`, `voiceSettings` + `updateVoiceSettings`, `voiceSettingsModalOpen` + `setVoiceSettingsModalOpen`, `audioUnlocked` + passive first-gesture unlock (`click`/`touchend`/`keydown`), WebAudio subtle chime khi iOS chặn `auto_listen`, `visibilitychange` & route-change cleanup, Wake Lock khi ở `SessionDetail`/`SubagentDetail`, `emitVoiceEvents(events, context)`, `registerActiveMessagesProvider`, `registerAutoListenHandler`.

#### UI components & integration (`web/src/components/` & `web/src/App.tsx`)
1. **`web/src/components/VoiceSettingsPanel.tsx`**: giao diện Tiếng Việt theo style `SettingsSheet`; banner cảnh báo HTTP nhắc bật HTTPS tunnel (ngrok/Tailscale) ngay trong cài đặt **Truy cập từ xa** của Agent Desk (không nhắc `./run.sh tailscale-https`); đủ 3 nhóm **Chung**, **Đọc văn bản (TTS)**, **Nhập giọng nói (STT)** + nút **Nghe thử**.
2. **`web/src/components/VoiceSettingsModal.tsx`**: dialog mở nhanh từ `SessionDetail` / `SubagentDetail`, đóng bằng backdrop hoặc `Escape`.
3. **`web/src/components/VoiceStatusStrip.tsx`**: pill mở khóa âm thanh iOS (`Chạm để bật âm thanh Voice`), pill `Đang đọc...` + `Dừng`, pill `Đang nghe...` + `interimTranscript` + `Dừng`, pill gợi ý có nút đóng.
4. **`web/src/App.tsx`**: bọc ứng dụng trong `VoiceRuntimeProvider`; phát `VoiceEvent` từ `applyAcpEvent` và `loadState` diff (guard `hasInitializedRef`); hiện `VoiceStatusStrip` gọn toàn cục khi đang ở ngoài `SessionDetail`/`SubagentDetail`; render `VoiceSettingsModal`.
5. **`web/src/components/SessionDetail.tsx`**: nút bật/tắt Voice nhanh + nút Cài đặt Voice ở `.detail-header-bar`; `VoiceStatusStrip` ngay trên `.composer`; nút Mic trong `.composer-row` khi `enabled && sttSupported`; nút loa `Đọc` / `Dừng` ở header mỗi tin nhắn assistant có văn bản sau sanitize; đăng ký `activeMessagesProvider` & `autoListenHandler`, đọc bước câu hỏi kế khi `QuestionWizardCard` đổi `stepIndex`.
6. **`web/src/components/SubagentDetail.tsx`**: nút bật/tắt Voice nhanh + nút Cài đặt Voice ở `.detail-header-bar`; `VoiceStatusStrip` trên `.subagent-footer`; nút Mic gọn trong `.subagent-footer` khi `enabled && sttSupported && subagentPermissions.length === 1`; nút loa trên tin nhắn assistant; `auto_listen` & đổi bước `QuestionWizardCard`.
7. **`web/src/components/NewSessionSheet.tsx`**: nút Mic `Nói yêu cầu` cạnh nhãn prompt khi `enabled && sttSupported` (chỉ nối chữ vào textarea, không tự tạo phiên; tự dừng nghe khi đóng sheet).
8. **`web/src/components/SettingsSheet.tsx`**: nhúng `<VoiceSettingsPanel standalone />` thành section **Điều khiển giọng nói (Voice)**.
9. **`web/src/styles.css`**: CSS responsive tương thích biến dark/light hiện có, vùng chạm tối thiểu `>= 36px` cho iOS Safari PWA.

### 5.3. `crates/app` (Desktop GPUI — Full TTS & Voice UI)

1. **`crates/app/src/voice_state.rs`** (state thuần, unit test không cần GPU):
   - `DesktopVoiceState`: `settings`, `available_voices`, `voices_loading`, `speaking`, `speaking_message_key`, `status_hint`, `last_announcement`, `seen_keys`, `prev_session_statuses`, `prev_subagent_statuses`, `prev_permission_ids`, `realtime_handled_targets`, `realtime_turn_seq`, `initialized`.
   - Các hàm thuần: `resolve_active_voice_target`, `apply_settings_patch`, `record_turn_started`, `plan_turn_completed_speech` (gồm nhánh `cancelled: true` cập nhật baseline & suppression), `plan_permission_speech`, `plan_question_step_speech`, `plan_snapshot_diff_speech`, `should_cancel_on_target_change`, `can_speak_message`, `mark_seen_key`.
2. **`crates/app/src/voice_view.rs`**:
   - Modal `ActiveModal::VoiceSettings` (bổ sung vào `crates/app/src/state.rs`, đóng bằng `Escape` hoặc backdrop).
   - Nội dung modal gồm 3 nhóm: **Chung** (bật/tắt Voice, ngôn ngữ `vi-VN`/`en-US`), **Đọc văn bản (TTS)** (tự đọc, mức độ hoàn tất `short`/`brief`/`full`, phạm vi `active_chat`/`all_sessions`, chọn giọng macOS `say` kèm nút làm mới, thanh tốc độ `0.8x..1.5x`, nút `Nghe thử`, `Dừng đọc`), **Nhập giọng nói (STT)** (lưu sẵn `inputMode`/`autoSend`/`voiceCommands` kèm ghi chú rõ sẽ bật Micro native ở nhịp **5D-2**, hiện tại có thể dùng macOS Dictation `Fn × 2`).
   - Nút bật/tắt nhanh Voice + nút mở Cài đặt Voice ở Chat Header, Subagent Header, và Sidebar footer.
   - Voice Status Strip (trong Chat/Subagent và pill gọn toàn cục khi đang đọc ở `Workflows`/`PullRequests`/`Extensions`) có `Đang đọc...`, `Dừng đọc`, `Đọc lại`.
   - Nút loa `Đọc` / `Dừng` ở header mỗi tin nhắn assistant trong `render_message_item` (cả Chat và Subagent) khi `voice.settings.enabled` và văn bản sau sanitize khác rỗng.
   - 4 lệnh Spotlight `Cmd+K` trong `SpotlightActionKind`: `ToggleVoiceMode`, `OpenVoiceSettings`, `StopVoiceSpeaking`, `ReplayVoiceAnnouncement`.
3. **Kết nối trong `crates/app/src/view.rs`:**
   - Khởi tạo `DesktopVoiceState` từ `SettingsStore::load_voice_settings()` và `DesktopVoiceRuntime::new(Arc::new(MacOsSayBackend::new()))`.
   - Poll/nhận `VoiceRuntimeEvent` từ channel nền để cập nhật `speaking`, `speaking_message_key`, `available_voices`, `status_hint` và gọi `cx.notify()`.
   - Gọi hàm lập kế hoạch đọc tại `apply_acp_event`, `handle_server_ui_event`, chuyển bước `QuestionWizardDraft`, và `replace_snapshot_with_meta`.
   - Dừng đọc tức thì khi tắt `enabled`, đổi pane/target trong chế độ `ActiveChat` (gồm cả `handle_focus_split_pane` và `handle_cycle_split_pane`), hoặc thoát app (`Drop`).

---

## 6. Những phần để mở cho người triển khai (What's Left to the Builder)

- Chi tiết CSS, khoảng cách, icon SVG nội tuyến và phối màu cụ thể theo theme hiện có của `web/src/styles.css` và `crates/app`.
- Câu chữ thông báo lỗi/trạng thái Tiếng Việt ngắn gọn, tự nhiên.
- Chi tiết test fixture cho Rust (`crates/core/src/voice/*`, `crates/app/src/voice_state.rs`) và TypeScript (`web/tests/voice*.test.ts` chạy bằng `node --experimental-strip-types --test`, dùng mock `window`/`navigator` thuần không kéo thêm `vitest`/`happy-dom`).

---

## 7. Cổng kiểm tra hoàn thành (Verification Gate)

- `node --experimental-strip-types --test web/tests/*.test.ts` — 100% pass (gồm `voiceSettings`, `voiceSanitizer`, `voiceCommands`, `voiceEngine`, `voiceDispatch`, `voiceEvents`).
- `cd web && npm run typecheck && npm run build` — 0 error, cập nhật `web/dist/`.
- `cargo fmt --all -- --check` — 0 diff.
- `cargo clippy --workspace --all-targets -- -D warnings` — 0 warning, 0 error.
- `cargo test --workspace` — 100% pass *(thêm `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` nếu cần trên macOS)*.
- `cargo build --bin agent-desk` — 0 warning, 0 error.
- Sau khi hoàn tất triển khai: cập nhật trạng thái **Nhịp 5D-1** (và để mở **Nhịp 5D-2**) trong [2026-12-04-workspace-init-and-roadmap-design.md](./2026-12-04-workspace-init-and-roadmap-design.md).
