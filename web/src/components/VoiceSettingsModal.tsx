import { useEffect } from "react";
import { useVoiceRuntime } from "../lib/useVoiceRuntime.tsx";
import { VoiceSettingsPanel } from "./VoiceSettingsPanel.tsx";

export function VoiceSettingsModal() {
  const { voiceSettingsModalOpen, setVoiceSettingsModalOpen } = useVoiceRuntime();

  useEffect(() => {
    if (!voiceSettingsModalOpen) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setVoiceSettingsModalOpen(false);
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [voiceSettingsModalOpen, setVoiceSettingsModalOpen]);

  if (!voiceSettingsModalOpen) return null;

  return (
    <div
      className="voice-modal-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget) {
          setVoiceSettingsModalOpen(false);
        }
      }}
    >
      <div
        className="voice-modal-card"
        role="dialog"
        aria-modal="true"
        aria-label="Voice settings"
      >
        <VoiceSettingsPanel onClose={() => setVoiceSettingsModalOpen(false)} />
      </div>
    </div>
  );
}
