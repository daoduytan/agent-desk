import { useVoiceRuntime } from "../lib/useVoiceRuntime.tsx";
import type {
  VoiceAnnounceScope,
  VoiceCompletionVerbosity,
  VoiceInputMode,
  VoiceLang,
} from "../lib/voiceSettings.ts";

const COMPLETION_VERBOSITY_OPTIONS: Array<{ value: VoiceCompletionVerbosity; label: string }> = [
  { value: "short", label: "Chỉ báo xong" },
  { value: "brief", label: "Tóm tắt" },
  { value: "full", label: "Đầy đủ" },
];

const ANNOUNCE_SCOPE_OPTIONS: Array<{ value: VoiceAnnounceScope; label: string }> = [
  { value: "active_chat", label: "Phiên đang mở" },
  { value: "all_sessions", label: "Tất cả phiên" },
];

const INPUT_MODE_OPTIONS: Array<{ value: VoiceInputMode; label: string }> = [
  { value: "tap_to_talk", label: "Chạm để nói" },
  { value: "auto_listen", label: "Tự nghe sau khi đọc" },
];

const LANG_OPTIONS: Array<{ value: VoiceLang; label: string }> = [
  { value: "vi-VN", label: "Tiếng Việt (vi-VN)" },
  { value: "en-US", label: "English (en-US)" },
];

function formatRateLabel(rate: number): string {
  return `${rate.toFixed(2).replace(/0$/, "")}x`;
}

export function VoiceSettingsPanel({
  standalone = false,
  onClose,
}: {
  standalone?: boolean;
  onClose?: () => void;
}) {
  const {
    voiceSettings,
    updateVoiceSettings,
    setVoiceSettingsModalOpen,
    capabilities,
    availableVoices,
    unlockAudio,
    testVoice,
  } = useVoiceRuntime();

  const hasSelectedVoice =
    Boolean(voiceSettings.voiceURI) &&
    availableVoices.some((v) => v.voiceURI === voiceSettings.voiceURI);

  const handleClose = () => {
    if (onClose) onClose();
    else setVoiceSettingsModalOpen(false);
  };

  const handleToggleMaster = () => {
    const nextEnabled = !voiceSettings.enabled;
    if (nextEnabled) unlockAudio();
    updateVoiceSettings({ enabled: nextEnabled });
  };

  const capabilityBanner =
    !capabilities.secureContext || !capabilities.sttSupported ? (
      <div className="voice-capability-note" role="note">
        <span aria-hidden="true">⚠</span>
        <span>
          {!capabilities.secureContext ? (
            <>
              Cần kết nối <strong>HTTPS</strong> để bật micro và nhận diện giọng nói trên điện thoại.
              Hãy bật HTTPS tunnel (ngrok hoặc Tailscale HTTPS) trong phần{" "}
              <strong>Truy cập từ xa</strong> của Agent Desk trên máy Mac rồi mở lại đường dẫn{" "}
              <code>https://...</code>.
            </>
          ) : (
            <>
              Trình duyệt này chưa hỗ trợ nhận diện giọng nói (SpeechRecognition). Bạn vẫn có thể
              dùng tính năng tự động đọc (TTS) nếu thiết bị hỗ trợ.
            </>
          )}
        </span>
      </div>
    ) : null;

  const generalRows = (
    <div className="voice-group">
      <div className="voice-group-label">Chung</div>

      <div className="voice-setting-row">
        <div className="voice-setting-info">
          <div className="voice-setting-title">Chế độ Voice</div>
          <div className="voice-setting-desc">
            {voiceSettings.enabled
              ? "Đang bật: Nghe phản hồi và nói lệnh trực tiếp trong phiên."
              : "Đang tắt: Bật để trao đổi 2 chiều bằng giọng nói với agent."}
          </div>
        </div>
        <button
          type="button"
          className={`voice-toggle-btn ${voiceSettings.enabled ? "is-on" : ""}`}
          aria-pressed={voiceSettings.enabled}
          aria-label="Chế độ Voice"
          onClick={handleToggleMaster}
        >
          {voiceSettings.enabled ? "Bật" : "Tắt"}
        </button>
      </div>

      <div className="voice-setting-row">
        <div className="voice-setting-info">
          <div className="voice-setting-title">Ngôn ngữ đọc &amp; nhận diện</div>
          <div className="voice-setting-desc">
            Áp dụng cho giọng đọc, câu thông báo và nhận diện micro.
          </div>
        </div>
        <div className="voice-segment" role="group" aria-label="Ngôn ngữ">
          {LANG_OPTIONS.map((opt) => (
            <button
              key={opt.value}
              type="button"
              aria-pressed={voiceSettings.lang === opt.value}
              className={`voice-segment-btn ${voiceSettings.lang === opt.value ? "is-active" : ""}`}
              onClick={() => updateVoiceSettings({ lang: opt.value, voiceURI: "" })}
            >
              {opt.label}
            </button>
          ))}
        </div>
      </div>

      <div className="voice-setting-row">
        <div className="voice-setting-info">
          <div className="voice-setting-title">Giữ sáng màn hình khi dùng Voice</div>
          <div className="voice-setting-desc">
            {capabilities.wakeLockSupported
              ? "Ngăn màn hình tự khóa khi đang mở Chat/Subagent ở chế độ Voice."
              : "Trình duyệt hiện tại không hỗ trợ Screen Wake Lock."}
          </div>
        </div>
        <button
          type="button"
          className={`voice-toggle-btn ${voiceSettings.keepScreenAwake ? "is-on" : ""}`}
          aria-pressed={voiceSettings.keepScreenAwake}
          onClick={() => updateVoiceSettings({ keepScreenAwake: !voiceSettings.keepScreenAwake })}
        >
          {voiceSettings.keepScreenAwake ? "Bật" : "Tắt"}
        </button>
      </div>
    </div>
  );

  const ttsRows = (
    <div className="voice-group">
      <div className="voice-group-label">Đọc văn bản (TTS)</div>

      <div className="voice-setting-row">
        <div className="voice-setting-info">
          <div className="voice-setting-title">Tự động đọc thông báo &amp; phản hồi</div>
          <div className="voice-setting-desc">
            Tự đọc khi agent trả lời xong, cần duyệt lệnh, đặt câu hỏi hoặc gặp lỗi.
          </div>
        </div>
        <button
          type="button"
          className={`voice-toggle-btn ${voiceSettings.autoSpeak ? "is-on" : ""}`}
          aria-pressed={voiceSettings.autoSpeak}
          onClick={() => updateVoiceSettings({ autoSpeak: !voiceSettings.autoSpeak })}
        >
          {voiceSettings.autoSpeak ? "Bật" : "Tắt"}
        </button>
      </div>

      <div className="voice-setting-row">
        <div className="voice-setting-info">
          <div className="voice-setting-title">Mức độ đọc khi hoàn tất</div>
          <div className="voice-setting-desc">
            Chọn chỉ báo tên dự án đã xong, tóm tắt ngắn hoặc bản đầy đủ đã lọc bỏ code.
          </div>
        </div>
        <div className="voice-segment" role="group" aria-label="Mức độ đọc khi hoàn tất">
          {COMPLETION_VERBOSITY_OPTIONS.map((opt) => (
            <button
              key={opt.value}
              type="button"
              aria-pressed={voiceSettings.completionVerbosity === opt.value}
              className={`voice-segment-btn ${
                voiceSettings.completionVerbosity === opt.value ? "is-active" : ""
              }`}
              onClick={() => updateVoiceSettings({ completionVerbosity: opt.value })}
            >
              {opt.label}
            </button>
          ))}
        </div>
      </div>

      <div className="voice-setting-row">
        <div className="voice-setting-info">
          <div className="voice-setting-title">Phạm vi thông báo</div>
          <div className="voice-setting-desc">
            Khi ở ngoài màn hình chat, chỉ đọc gọn số phiên đã xong theo tên dự án.
          </div>
        </div>
        <div className="voice-segment" role="group" aria-label="Phạm vi thông báo">
          {ANNOUNCE_SCOPE_OPTIONS.map((opt) => (
            <button
              key={opt.value}
              type="button"
              aria-pressed={voiceSettings.announceScope === opt.value}
              className={`voice-segment-btn ${
                voiceSettings.announceScope === opt.value ? "is-active" : ""
              }`}
              onClick={() => updateVoiceSettings({ announceScope: opt.value })}
            >
              {opt.label}
            </button>
          ))}
        </div>
      </div>

      <div className="voice-setting-row">
        <div className="voice-setting-info">
          <div className="voice-setting-title">Giọng đọc</div>
          <div className="voice-setting-desc">
            Chọn giọng có sẵn trên thiết bị hoặc tự động chọn theo ngôn ngữ.
          </div>
        </div>
        <select
          aria-label="Giọng đọc"
          className="voice-select"
          value={voiceSettings.voiceURI}
          disabled={!capabilities.ttsSupported}
          onChange={(e) => updateVoiceSettings({ voiceURI: e.target.value })}
        >
          <option value="">Mặc định theo ngôn ngữ</option>
          {voiceSettings.voiceURI && !hasSelectedVoice && (
            <option value={voiceSettings.voiceURI}>{voiceSettings.voiceURI}</option>
          )}
          {availableVoices.map((voice) => (
            <option key={voice.voiceURI} value={voice.voiceURI}>
              {voice.name} ({voice.lang})
            </option>
          ))}
        </select>
      </div>

      <div className="voice-setting-row">
        <div className="voice-setting-info">
          <div className="voice-setting-title">Tốc độ đọc</div>
          <div className="voice-setting-desc">Điều chỉnh từ 0.8x đến 1.5x và bấm Nghe thử.</div>
        </div>
        <div className="voice-rate-control">
          <input
            type="range"
            min={0.8}
            max={1.5}
            step={0.05}
            value={voiceSettings.rate}
            aria-label="Tốc độ đọc"
            className="voice-rate-slider"
            onChange={(e) => updateVoiceSettings({ rate: Number(e.target.value) })}
          />
          <span className="voice-rate-value">{formatRateLabel(voiceSettings.rate)}</span>
          <button
            type="button"
            className="btn btn--sm"
            disabled={!capabilities.ttsSupported}
            onClick={() => testVoice()}
          >
            Nghe thử
          </button>
        </div>
      </div>
    </div>
  );

  const sttRows = (
    <div className="voice-group">
      <div className="voice-group-label">Nhập giọng nói (STT)</div>

      <div className="voice-setting-row">
        <div className="voice-setting-info">
          <div className="voice-setting-title">Cách bật micro</div>
          <div className="voice-setting-desc">
            Trên iOS Safari, nếu trình duyệt chặn tự bật micro bạn chỉ cần chạm nút Mic.
          </div>
        </div>
        <div className="voice-segment" role="group" aria-label="Cách bật micro">
          {INPUT_MODE_OPTIONS.map((opt) => (
            <button
              key={opt.value}
              type="button"
              aria-pressed={voiceSettings.inputMode === opt.value}
              className={`voice-segment-btn ${
                voiceSettings.inputMode === opt.value ? "is-active" : ""
              }`}
              onClick={() => updateVoiceSettings({ inputMode: opt.value })}
            >
              {opt.label}
            </button>
          ))}
        </div>
      </div>

      <div className="voice-setting-row">
        <div className="voice-setting-info">
          <div className="voice-setting-title">Tự gửi sau khi nói xong</div>
          <div className="voice-setting-desc">
            Tắt để điền chữ vào ô nhập cho bạn kiểm tra và chỉnh sửa trước khi gửi.
          </div>
        </div>
        <button
          type="button"
          className={`voice-toggle-btn ${voiceSettings.autoSend ? "is-on" : ""}`}
          aria-pressed={voiceSettings.autoSend}
          onClick={() => updateVoiceSettings({ autoSend: !voiceSettings.autoSend })}
        >
          {voiceSettings.autoSend ? "Bật" : "Tắt"}
        </button>
      </div>

      <div className="voice-setting-row">
        <div className="voice-setting-info">
          <div className="voice-setting-title">Lệnh thoại duyệt &amp; trả lời</div>
          <div className="voice-setting-desc">
            Nhận diện các lệnh ngắn như &ldquo;duyệt&rdquo; / &ldquo;1&rdquo;, &ldquo;bỏ qua&rdquo; /
            &ldquo;2&rdquo;, &ldquo;chọn 1&rdquo;, &ldquo;chọn đề xuất&rdquo;, &ldquo;gửi&rdquo;,
            &ldquo;đọc lại&rdquo;, &ldquo;dừng đọc&rdquo;.
          </div>
        </div>
        <button
          type="button"
          className={`voice-toggle-btn ${voiceSettings.voiceCommands ? "is-on" : ""}`}
          aria-pressed={voiceSettings.voiceCommands}
          onClick={() => updateVoiceSettings({ voiceCommands: !voiceSettings.voiceCommands })}
        >
          {voiceSettings.voiceCommands ? "Bật" : "Tắt"}
        </button>
      </div>
    </div>
  );

  return (
    <section className={`voice-settings-panel ${standalone ? "is-standalone" : ""}`}>
      {!standalone && (
        <div className="voice-panel-head">
          <span className="voice-panel-title">Cài đặt Voice</span>
          <button
            type="button"
            className="icon-btn"
            aria-label="Đóng cài đặt Voice"
            onClick={handleClose}
          >
            ×
          </button>
        </div>
      )}
      {capabilityBanner}
      {generalRows}
      {ttsRows}
      {sttRows}
    </section>
  );
}
