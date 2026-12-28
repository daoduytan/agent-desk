import { useVoiceRuntime } from "../lib/useVoiceRuntime.tsx";
import type {
  VoiceAnnounceScope,
  VoiceCompletionVerbosity,
  VoiceInputMode,
  VoiceLang,
} from "../lib/voiceSettings.ts";

const COMPLETION_VERBOSITY_OPTIONS: Array<{ value: VoiceCompletionVerbosity; label: string }> = [
  { value: "short", label: "Done only" },
  { value: "brief", label: "Brief" },
  { value: "full", label: "Full" },
];

const ANNOUNCE_SCOPE_OPTIONS: Array<{ value: VoiceAnnounceScope; label: string }> = [
  { value: "active_chat", label: "Active session" },
  { value: "all_sessions", label: "All sessions" },
];

const INPUT_MODE_OPTIONS: Array<{ value: VoiceInputMode; label: string }> = [
  { value: "tap_to_talk", label: "Tap to talk" },
  { value: "auto_listen", label: "Auto-listen after speaking" },
];

const LANG_OPTIONS: Array<{ value: VoiceLang; label: string }> = [
  { value: "vi-VN", label: "Vietnamese (vi-VN)" },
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
              An <strong>HTTPS</strong> connection is required to enable the microphone and speech
              recognition on mobile. Enable an HTTPS tunnel (ngrok or Tailscale HTTPS) under{" "}
              <strong>Remote Access</strong> in Agent Desk on your Mac, then reopen the{" "}
              <code>https://...</code> URL.
            </>
          ) : (
            <>
              This browser does not support speech recognition (SpeechRecognition). You can still
              use auto-speak (TTS) if your device supports it.
            </>
          )}
        </span>
      </div>
    ) : null;

  const generalRows = (
    <div className="voice-group">
      <div className="voice-group-label">General</div>

      <div className="voice-setting-row">
        <div className="voice-setting-info">
          <div className="voice-setting-title">Voice mode</div>
          <div className="voice-setting-desc">
            {voiceSettings.enabled
              ? "Enabled: Hear responses and speak commands directly in the session."
              : "Disabled: Enable to talk two-way with the agent using your voice."}
          </div>
        </div>
        <button
          type="button"
          className={`voice-toggle-btn ${voiceSettings.enabled ? "is-on" : ""}`}
          aria-pressed={voiceSettings.enabled}
          aria-label="Voice mode"
          onClick={handleToggleMaster}
        >
          {voiceSettings.enabled ? "On" : "Off"}
        </button>
      </div>

      <div className="voice-setting-row">
        <div className="voice-setting-info">
          <div className="voice-setting-title">Speech &amp; recognition language</div>
          <div className="voice-setting-desc">
            Applies to speech voice, announcements, and microphone recognition.
          </div>
        </div>
        <div className="voice-segment" role="group" aria-label="Language">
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
          <div className="voice-setting-title">Keep screen awake in Voice mode</div>
          <div className="voice-setting-desc">
            {capabilities.wakeLockSupported
              ? "Prevents the screen from auto-locking while Chat/Subagent is open in Voice mode."
              : "This browser does not support Screen Wake Lock."}
          </div>
        </div>
        <button
          type="button"
          className={`voice-toggle-btn ${voiceSettings.keepScreenAwake ? "is-on" : ""}`}
          aria-pressed={voiceSettings.keepScreenAwake}
          onClick={() => updateVoiceSettings({ keepScreenAwake: !voiceSettings.keepScreenAwake })}
        >
          {voiceSettings.keepScreenAwake ? "On" : "Off"}
        </button>
      </div>
    </div>
  );

  const ttsRows = (
    <div className="voice-group">
      <div className="voice-group-label">Text-to-speech (TTS)</div>

      <div className="voice-setting-row">
        <div className="voice-setting-info">
          <div className="voice-setting-title">Auto-speak alerts &amp; responses</div>
          <div className="voice-setting-desc">
            Automatically reads aloud when the agent finishes, needs approval, asks a question, or errors.
          </div>
        </div>
        <button
          type="button"
          className={`voice-toggle-btn ${voiceSettings.autoSpeak ? "is-on" : ""}`}
          aria-pressed={voiceSettings.autoSpeak}
          onClick={() => updateVoiceSettings({ autoSpeak: !voiceSettings.autoSpeak })}
        >
          {voiceSettings.autoSpeak ? "On" : "Off"}
        </button>
      </div>

      <div className="voice-setting-row">
        <div className="voice-setting-info">
          <div className="voice-setting-title">Completion verbosity</div>
          <div className="voice-setting-desc">
            Choose to announce only the project name, a brief summary, or the full reply without code.
          </div>
        </div>
        <div className="voice-segment" role="group" aria-label="Completion verbosity">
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
          <div className="voice-setting-title">Announcement scope</div>
          <div className="voice-setting-desc">
            When outside the chat screen, only read a short count of finished sessions per project.
          </div>
        </div>
        <div className="voice-segment" role="group" aria-label="Announcement scope">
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
          <div className="voice-setting-title">Voice</div>
          <div className="voice-setting-desc">
            Choose an available device voice or auto-select by language.
          </div>
        </div>
        <select
          aria-label="Voice"
          className="voice-select"
          value={voiceSettings.voiceURI}
          disabled={!capabilities.ttsSupported}
          onChange={(e) => updateVoiceSettings({ voiceURI: e.target.value })}
        >
          <option value="">Default for language</option>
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
          <div className="voice-setting-title">Speech rate</div>
          <div className="voice-setting-desc">Adjust from 0.8x to 1.5x and tap Test.</div>
        </div>
        <div className="voice-rate-control">
          <input
            type="range"
            min={0.8}
            max={1.5}
            step={0.05}
            value={voiceSettings.rate}
            aria-label="Speech rate"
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
            Test
          </button>
        </div>
      </div>
    </div>
  );

  const sttRows = (
    <div className="voice-group">
      <div className="voice-group-label">Speech-to-text (STT)</div>

      <div className="voice-setting-row">
        <div className="voice-setting-info">
          <div className="voice-setting-title">Microphone activation</div>
          <div className="voice-setting-desc">
            On iOS Safari, if auto-listen is blocked, simply tap the Mic button.
          </div>
        </div>
        <div className="voice-segment" role="group" aria-label="Microphone activation">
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
          <div className="voice-setting-title">Auto-send after speaking</div>
          <div className="voice-setting-desc">
            Turn off to insert transcribed text into the input so you can review and edit before sending.
          </div>
        </div>
        <button
          type="button"
          className={`voice-toggle-btn ${voiceSettings.autoSend ? "is-on" : ""}`}
          aria-pressed={voiceSettings.autoSend}
          onClick={() => updateVoiceSettings({ autoSend: !voiceSettings.autoSend })}
        >
          {voiceSettings.autoSend ? "On" : "Off"}
        </button>
      </div>

      <div className="voice-setting-row">
        <div className="voice-setting-info">
          <div className="voice-setting-title">Approval &amp; reply voice commands</div>
          <div className="voice-setting-desc">
            Recognize short commands like &ldquo;approve&rdquo; / &ldquo;1&rdquo;, &ldquo;skip&rdquo; /
            &ldquo;2&rdquo;, &ldquo;pick 1&rdquo;, &ldquo;pick recommended&rdquo;, &ldquo;send&rdquo;,
            &ldquo;repeat&rdquo;, &ldquo;stop speaking&rdquo;.
          </div>
        </div>
        <button
          type="button"
          className={`voice-toggle-btn ${voiceSettings.voiceCommands ? "is-on" : ""}`}
          aria-pressed={voiceSettings.voiceCommands}
          onClick={() => updateVoiceSettings({ voiceCommands: !voiceSettings.voiceCommands })}
        >
          {voiceSettings.voiceCommands ? "On" : "Off"}
        </button>
      </div>
    </div>
  );

  return (
    <section className={`voice-settings-panel ${standalone ? "is-standalone" : ""}`}>
      {!standalone && (
        <div className="voice-panel-head">
          <span className="voice-panel-title">Voice settings</span>
          <button
            type="button"
            className="icon-btn"
            aria-label="Close voice settings"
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
