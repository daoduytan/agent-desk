import { useVoiceRuntime } from "../lib/useVoiceRuntime.tsx";

export function VoiceStatusStrip({
  compact = false,
  embedded = false,
  hideSpeaking = false,
  hideHint = false,
}: {
  compact?: boolean;
  embedded?: boolean;
  hideSpeaking?: boolean;
  hideHint?: boolean;
}) {
  const {
    voiceSettings,
    capabilities,
    audioUnlocked,
    speaking,
    listening,
    interimTranscript,
    statusHint,
    unlockAudio,
    stopSpeaking,
    stopListening,
    clearStatusHint,
  } = useVoiceRuntime();

  const showUnlockPill =
    voiceSettings.enabled &&
    voiceSettings.autoSpeak &&
    capabilities.ttsSupported &&
    !audioUnlocked;
  const showSpeaking = !hideSpeaking && speaking;
  const showListening = listening;
  const showHint = !hideHint && Boolean(statusHint);

  if (!showUnlockPill && !showSpeaking && !showListening && !showHint) {
    return null;
  }

  return (
    <div
      className={`voice-status-strip${compact ? " voice-status-strip--compact" : ""}${
        embedded ? " voice-status-strip--embedded" : ""
      }`}
      role="status"
      aria-live="polite"
    >
      {showUnlockPill && (
        <button
          type="button"
          className="voice-pill voice-pill--unlock"
          onClick={() => unlockAudio()}
        >
          <span>🔊 Tap to enable Voice audio</span>
        </button>
      )}

      {showSpeaking && (
        <div className="voice-pill voice-pill--speaking">
          <span className="voice-pill-label">
            <span className="voice-eq" aria-hidden="true">
              <span />
              <span />
              <span />
            </span>
            <span>Speaking...</span>
          </span>
          <button
            type="button"
            className="voice-pill-btn"
            aria-label="Stop speaking"
            onClick={() => stopSpeaking()}
          >
            Stop
          </button>
        </div>
      )}

      {showListening && (
        <div className="voice-pill voice-pill--listening">
          <span className="voice-pill-label">
            <span className="voice-listen-dot" aria-hidden="true" />
            <span>Listening...</span>
          </span>
          {interimTranscript && <span className="voice-interim-text">{interimTranscript}</span>}
          <button
            type="button"
            className="voice-pill-btn"
            aria-label="Stop listening"
            onClick={() => stopListening()}
          >
            Stop
          </button>
        </div>
      )}

      {showHint && (
        <div className="voice-pill voice-pill--hint">
          <span className="voice-hint-text">{statusHint}</span>
          <button
            type="button"
            className="voice-hint-close"
            aria-label="Dismiss Voice hint"
            onClick={() => clearStatusHint()}
          >
            ×
          </button>
        </div>
      )}
    </div>
  );
}
