import React, {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import type { ChatMessage, PendingPermissionInfo } from "../types.ts";
import {
  createVoiceEngine,
  type VoiceCapabilities,
  type VoiceEngine,
} from "./voiceEngine.ts";
import { createSeenKeyTracker, type VoiceEvent } from "./voiceEvents.ts";
import {
  buildCommandConfirmation,
  buildCompletionAnnouncement,
  buildCompletionCountAnnouncement,
  buildErrorAnnouncement,
  buildPermissionAnnouncement,
  sanitizeForSpeech,
  TEST_VOICE_SAMPLES,
  type VoiceConfirmationKind,
} from "./voiceSanitizer.ts";
import {
  loadVoiceSettings,
  saveVoiceSettings,
  type VoiceSettings,
} from "./voiceSettings.ts";

const AUTO_LISTEN_ECHO_GUARD_MS = 400;

export const TAP_MIC_REPLY_HINT = "Chạm mic để trả lời.";

export interface VoiceViewContext {
  screen: "chat" | "subagent" | "other";
  activeSessionId: string | null;
  activeSubagentId: string | null;
}

export interface VoiceRuntimeValue {
  voiceSettings: VoiceSettings;
  updateVoiceSettings(patch: Partial<VoiceSettings>): void;
  voiceSettingsModalOpen: boolean;
  setVoiceSettingsModalOpen(open: boolean): void;
  capabilities: VoiceCapabilities;
  audioUnlocked: boolean;
  speaking: boolean;
  speakingMessageId: string | null;
  listening: boolean;
  interimTranscript: string;
  statusHint: string;
  availableVoices: SpeechSynthesisVoice[];
  unlockAudio(): void;
  clearStatusHint(): void;
  setStatusHint(msg: string): void;
  speakMessage(message: Pick<ChatMessage, "id" | "content">): void;
  speakConfirmation(
    kind: VoiceConfirmationKind,
    detail?: { optionNumber?: number; waitForConfirm?: boolean },
    autoListenAfter?: boolean
  ): void;
  speakPermissionStep(
    permission: PendingPermissionInfo,
    stepIndex: number,
    projectName: string,
    autoListenAfter?: boolean
  ): void;
  replayLastAnnouncement(): void;
  stopSpeaking(): void;
  startListening(onFinal: (transcript: string) => void): boolean;
  stopListening(): void;
  testVoice(): void;
  emitVoiceEvents(events: VoiceEvent[], permissions: PendingPermissionInfo[]): void;
  registerActiveMessagesProvider(provider: (() => ChatMessage[]) | null): () => void;
  registerAutoListenHandler(
    handler: ((transcript: string) => void) | null,
    canAutoListen?: () => boolean
  ): () => void;
}

const VoiceRuntimeContext = createContext<VoiceRuntimeValue | null>(null);

function isPageHidden(): boolean {
  return typeof document !== "undefined" && document.visibilityState === "hidden";
}

function isToolOnlyMessage(msg: ChatMessage): boolean {
  return msg.content.trim().length === 0 && msg.toolName.trim().length > 0;
}

function findLatestAssistantMessage(messages: ChatMessage[]): ChatMessage | null {
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    const msg = messages[i];
    if (msg.role === "user") return null;
    if (msg.role === "assistant" && !isToolOnlyMessage(msg)) return msg;
  }
  return null;
}

function isEventActive(event: VoiceEvent, view: VoiceViewContext): boolean {
  if (view.screen === "chat" && view.activeSessionId) {
    if (event.kind === "permission") {
      return view.activeSessionId === event.sessionId;
    }
    return !event.subagentId && view.activeSessionId === event.sessionId;
  }
  if (view.screen === "subagent") {
    return (
      Boolean(event.subagentId) &&
      view.activeSessionId === event.sessionId &&
      view.activeSubagentId === event.subagentId
    );
  }
  return false;
}

function playSubtleChime(): void {
  try {
    const AudioCtx =
      window.AudioContext ||
      (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
    if (!AudioCtx) return;
    const ctx = new AudioCtx();
    const osc = ctx.createOscillator();
    const gain = ctx.createGain();
    osc.type = "sine";
    osc.frequency.value = 660;
    gain.gain.value = 0.04;
    osc.connect(gain);
    gain.connect(ctx.destination);
    osc.start();
    osc.stop(ctx.currentTime + 0.12);
    window.setTimeout(() => {
      void ctx.close().catch(() => {});
    }, 250);
  } catch {
    // Ignore WebAudio failures on restricted browsers.
  }
}

interface LastAnnouncementRecord {
  text: string;
  autoListenAfter: boolean;
}

export function VoiceRuntimeProvider({
  viewContext,
  engine: injectedEngine,
  children,
}: {
  viewContext: VoiceViewContext;
  engine?: VoiceEngine;
  children: React.ReactNode;
}) {
  const internalEngineRef = useRef<VoiceEngine | null>(null);
  if (!injectedEngine && !internalEngineRef.current) {
    internalEngineRef.current = createVoiceEngine();
  }
  const engine = injectedEngine ?? internalEngineRef.current!;
  const capabilities = useMemo(() => engine.getCapabilities(), [engine]);

  const [voiceSettings, setVoiceSettings] = useState<VoiceSettings>(() => loadVoiceSettings());
  const voiceSettingsRef = useRef(voiceSettings);
  voiceSettingsRef.current = voiceSettings;

  const viewContextRef = useRef(viewContext);
  viewContextRef.current = viewContext;

  const [voiceSettingsModalOpen, setVoiceSettingsModalOpen] = useState(false);
  const [audioUnlocked, setAudioUnlocked] = useState(false);
  const audioUnlockedRef = useRef(false);

  const [speaking, setSpeaking] = useState(false);
  const [speakingMessageId, setSpeakingMessageId] = useState<string | null>(null);
  const [listening, setListening] = useState(false);
  const [interimTranscript, setInterimTranscript] = useState("");
  const [statusHint, setStatusHint] = useState("");
  const [availableVoices, setAvailableVoices] = useState<SpeechSynthesisVoice[]>(() =>
    engine.getVoices(voiceSettings.lang)
  );

  const speechSeqRef = useRef(0);
  const activeSpeechIdRef = useRef<string | null>(null);
  const pendingSpeechIdsRef = useRef<Set<string>>(new Set());
  const listeningRef = useRef(false);
  const autoListenTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const autoListenHandlerRef = useRef<{
    handler: (transcript: string) => void;
    canAutoListen?: () => boolean;
  } | null>(null);
  const activeMessagesProviderRef = useRef<(() => ChatMessage[]) | null>(null);
  const lastAnnouncementRef = useRef<LastAnnouncementRecord | null>(null);
  const seenKeysRef = useRef(createSeenKeyTracker(250));
  const wakeLockRequestedRef = useRef(false);
  const prevRouteKeyRef = useRef<string | null>(null);
  const prevEnabledRef = useRef(voiceSettings.enabled);

  const clearAutoListenTimer = useCallback(() => {
    if (autoListenTimerRef.current !== null) {
      clearTimeout(autoListenTimerRef.current);
      autoListenTimerRef.current = null;
    }
  }, []);

  const unlockAudio = useCallback(() => {
    if (audioUnlockedRef.current || !capabilities.ttsSupported) return;
    const ok = engine.unlockTts();
    if (ok !== false) {
      audioUnlockedRef.current = true;
      setAudioUnlocked(true);
    }
  }, [capabilities.ttsSupported, engine]);

  const clearStatusHint = useCallback(() => setStatusHint(""), []);

  const stopSpeaking = useCallback(() => {
    clearAutoListenTimer();
    pendingSpeechIdsRef.current.clear();
    activeSpeechIdRef.current = null;
    setSpeaking(false);
    setSpeakingMessageId(null);
    engine.stopSpeaking();
  }, [clearAutoListenTimer, engine]);

  const updateVoiceSettings = useCallback((patch: Partial<VoiceSettings>) => {
    const next = saveVoiceSettings(patch, voiceSettingsRef.current);
    voiceSettingsRef.current = next;
    setVoiceSettings(next);
  }, []);

  const startListeningInternal = useCallback(
    (onFinal: (transcript: string) => void, isAutoListen: boolean): boolean => {
      clearAutoListenTimer();
      if (!isAutoListen) {
        unlockAudio();
      }
      let settled = false;
      const started = engine.startListening(voiceSettingsRef.current, {
        onStart: () => {
          listeningRef.current = true;
          setListening(true);
          setInterimTranscript("");
          setStatusHint("");
        },
        onInterim: (text) => setInterimTranscript(text),
        onFinal: (text) => {
          setInterimTranscript("");
          onFinal(text);
        },
        onEnd: () => {
          settled = true;
          listeningRef.current = false;
          setListening(false);
          setInterimTranscript("");
        },
        onError: (code, message) => {
          settled = true;
          listeningRef.current = false;
          setListening(false);
          setInterimTranscript("");
          if (
            isAutoListen &&
            (code === "not-allowed" || code === "service-not-allowed" || code === "start-failed")
          ) {
            playSubtleChime();
            setStatusHint(TAP_MIC_REPLY_HINT);
            return;
          }
          if (code === "aborted") return;
          setStatusHint(message || "Không thể nhận diện giọng nói. Vui lòng thử lại.");
        },
      });
      if (started && !settled && !isAutoListen) {
        listeningRef.current = true;
        setListening(true);
      }
      return started;
    },
    [clearAutoListenTimer, engine, unlockAudio]
  );

  const startListening = useCallback(
    (onFinal: (transcript: string) => void) => startListeningInternal(onFinal, false),
    [startListeningInternal]
  );

  const stopListening = useCallback(() => {
    clearAutoListenTimer();
    engine.stopListening();
  }, [clearAutoListenTimer, engine]);

  const canAutoListenNow = useCallback((): boolean => {
    const settings = voiceSettingsRef.current;
    const view = viewContextRef.current;
    if (!settings.enabled || settings.inputMode !== "auto_listen") return false;
    if (!capabilities.sttSupported || isPageHidden()) return false;
    if (view.screen !== "chat" && view.screen !== "subagent") return false;
    const reg = autoListenHandlerRef.current;
    if (!reg) return false;
    return reg.canAutoListen ? reg.canAutoListen() : true;
  }, [capabilities.sttSupported]);

  const enqueueRuntimeSpeech = useCallback(
    (opts: {
      text: string;
      priority: "normal" | "high";
      messageId?: string;
      autoListenAfter?: boolean;
      recordAsLastAnnouncement?: boolean;
    }) => {
      const trimmed = opts.text.trim();
      if (!trimmed || !capabilities.ttsSupported) return;

      clearAutoListenTimer();
      const itemId = `voice-${++speechSeqRef.current}`;
      const autoListenAfter = Boolean(opts.autoListenAfter);
      if (opts.recordAsLastAnnouncement) {
        lastAnnouncementRef.current = { text: trimmed, autoListenAfter };
      }

      pendingSpeechIdsRef.current.add(itemId);
      engine.enqueueSpeech({
        id: itemId,
        text: trimmed,
        priority: opts.priority,
        messageId: opts.messageId,
        autoListenAfter,
        settings: voiceSettingsRef.current,
        onStart: () => {
          clearAutoListenTimer();
          activeSpeechIdRef.current = itemId;
          setSpeaking(true);
          setSpeakingMessageId(opts.messageId ?? null);
        },
        onEnd: (completed) => {
          pendingSpeechIdsRef.current.delete(itemId);
          if (activeSpeechIdRef.current === itemId) {
            activeSpeechIdRef.current = null;
            setSpeaking(false);
            setSpeakingMessageId(null);
          }
          if (!completed || !autoListenAfter || pendingSpeechIdsRef.current.size > 0) {
            return;
          }
          if (!canAutoListenNow()) return;
          clearAutoListenTimer();
          autoListenTimerRef.current = setTimeout(() => {
            autoListenTimerRef.current = null;
            if (
              pendingSpeechIdsRef.current.size > 0 ||
              activeSpeechIdRef.current !== null ||
              listeningRef.current
            ) {
              return;
            }
            if (!canAutoListenNow()) return;
            const reg = autoListenHandlerRef.current;
            if (!reg) return;
            startListeningInternal(reg.handler, true);
          }, AUTO_LISTEN_ECHO_GUARD_MS);
        },
        onError: () => {
          pendingSpeechIdsRef.current.delete(itemId);
          if (activeSpeechIdRef.current === itemId) {
            activeSpeechIdRef.current = null;
            setSpeaking(false);
            setSpeakingMessageId(null);
          }
        },
      });
    },
    [canAutoListenNow, capabilities.ttsSupported, clearAutoListenTimer, engine, startListeningInternal]
  );

  const speakMessage = useCallback(
    (message: Pick<ChatMessage, "id" | "content">) => {
      unlockAudio();
      const lang = voiceSettingsRef.current.lang;
      const sanitized = sanitizeForSpeech(message.content, { lang });
      if (!sanitized) return;
      enqueueRuntimeSpeech({
        text: sanitized,
        priority: "high",
        messageId: message.id,
        autoListenAfter: false,
        recordAsLastAnnouncement: true,
      });
    },
    [enqueueRuntimeSpeech, unlockAudio]
  );

  const speakConfirmation = useCallback(
    (
      kind: VoiceConfirmationKind,
      detail?: { optionNumber?: number; waitForConfirm?: boolean },
      autoListenAfter = false
    ) => {
      const settings = voiceSettingsRef.current;
      if (!settings.enabled || !capabilities.ttsSupported) return;
      const text = buildCommandConfirmation(kind, settings.lang, detail);
      if (!text) return;
      enqueueRuntimeSpeech({ text, priority: "high", autoListenAfter });
    },
    [capabilities.ttsSupported, enqueueRuntimeSpeech]
  );

  const speakPermissionStep = useCallback(
    (
      permission: PendingPermissionInfo,
      stepIndex: number,
      projectName: string,
      autoListenAfter = true
    ) => {
      const settings = voiceSettingsRef.current;
      if (!settings.enabled || !settings.autoSpeak || !capabilities.ttsSupported) return;
      if (isPageHidden()) return;
      const dedupeKey = `permission:${permission.id}:${stepIndex}`;
      if (!seenKeysRef.current.mark(dedupeKey)) return;
      const text = buildPermissionAnnouncement(permission, stepIndex, settings.lang, projectName);
      enqueueRuntimeSpeech({
        text,
        priority: "high",
        autoListenAfter,
        recordAsLastAnnouncement: true,
      });
    },
    [capabilities.ttsSupported, enqueueRuntimeSpeech]
  );

  const replayLastAnnouncement = useCallback(() => {
    const last = lastAnnouncementRef.current;
    if (!last) return;
    unlockAudio();
    enqueueRuntimeSpeech({
      text: last.text,
      priority: "high",
      autoListenAfter: last.autoListenAfter,
    });
  }, [enqueueRuntimeSpeech, unlockAudio]);

  const testVoice = useCallback(() => {
    unlockAudio();
    const sample = TEST_VOICE_SAMPLES[voiceSettingsRef.current.lang] ?? TEST_VOICE_SAMPLES["vi-VN"];
    enqueueRuntimeSpeech({ text: sample, priority: "high", autoListenAfter: false });
  }, [enqueueRuntimeSpeech, unlockAudio]);

  const emitVoiceEvents = useCallback(
    (events: VoiceEvent[], permissions: PendingPermissionInfo[]) => {
      if (!events.length) return;
      const settings = voiceSettingsRef.current;
      if (!settings.enabled || !settings.autoSpeak || !capabilities.ttsSupported) return;
      if (isPageHidden()) return;

      const view = viewContextRef.current;
      let backgroundCount = 0;
      const backgroundProjects: string[] = [];

      for (const event of events) {
        const active = isEventActive(event, view);

        if (event.kind === "completed") {
          if (active) {
            if (!seenKeysRef.current.mark(event.dedupeKey)) continue;
            const latestMessages = activeMessagesProviderRef.current?.() ?? [];
            const lastAssistant = event.assistantText
              ? { content: event.assistantText }
              : findLatestAssistantMessage(latestMessages);
            const text = buildCompletionAnnouncement(
              { projectName: event.projectName, summary: event.summary },
              lastAssistant,
              settings.lang,
              settings.completionVerbosity
            );
            enqueueRuntimeSpeech({
              text,
              priority: "normal",
              autoListenAfter: true,
              recordAsLastAnnouncement: true,
            });
          } else if (settings.announceScope === "all_sessions") {
            if (seenKeysRef.current.mark(`bg-${event.dedupeKey}`)) {
              backgroundCount += 1;
              if (event.projectName) backgroundProjects.push(event.projectName);
            }
          }
          continue;
        }

        if (event.kind === "permission") {
          if (!active && settings.announceScope !== "all_sessions") continue;
          const perm = permissions.find((p) => p.id === event.permissionId);
          if (!perm) continue;
          if (!seenKeysRef.current.mark(event.dedupeKey)) continue;
          const text = buildPermissionAnnouncement(
            perm,
            event.stepIndex,
            settings.lang,
            event.projectName
          );
          enqueueRuntimeSpeech({
            text,
            priority: "high",
            autoListenAfter: active,
            recordAsLastAnnouncement: true,
          });
          continue;
        }

        if (event.kind === "error") {
          if (!active && settings.announceScope !== "all_sessions") continue;
          if (!seenKeysRef.current.mark(event.dedupeKey)) continue;
          const text = buildErrorAnnouncement(
            { summary: event.summary, projectName: event.projectName },
            settings.lang
          );
          enqueueRuntimeSpeech({
            text,
            priority: "normal",
            autoListenAfter: false,
            recordAsLastAnnouncement: true,
          });
        }
      }

      if (backgroundCount > 0) {
        const countText = buildCompletionCountAnnouncement(
          backgroundCount,
          settings.lang,
          backgroundProjects
        );
        enqueueRuntimeSpeech({
          text: countText,
          priority: "normal",
          autoListenAfter: false,
          recordAsLastAnnouncement: true,
        });
      }
    },
    [capabilities.ttsSupported, enqueueRuntimeSpeech]
  );

  const registerActiveMessagesProvider = useCallback(
    (provider: (() => ChatMessage[]) | null) => {
      activeMessagesProviderRef.current = provider;
      return () => {
        if (activeMessagesProviderRef.current === provider) {
          activeMessagesProviderRef.current = null;
        }
      };
    },
    []
  );

  const registerAutoListenHandler = useCallback(
    (handler: ((transcript: string) => void) | null, canAutoListen?: () => boolean) => {
      if (!handler) {
        autoListenHandlerRef.current = null;
        return () => {};
      }
      const entry = { handler, canAutoListen };
      autoListenHandlerRef.current = entry;
      return () => {
        if (autoListenHandlerRef.current === entry) {
          autoListenHandlerRef.current = null;
        }
      };
    },
    []
  );

  useEffect(() => {
    const refresh = () => setAvailableVoices(engine.getVoices(voiceSettingsRef.current.lang));
    refresh();
    return engine.onVoicesChanged(refresh);
  }, [engine, voiceSettings.lang]);

  useEffect(() => {
    if (!capabilities.ttsSupported || audioUnlocked || typeof document === "undefined") return;
    const events = ["click", "touchend", "keydown"] as const;
    const cleanup = () => {
      for (const evt of events) {
        document.removeEventListener(evt, onGesture, true);
      }
    };
    const onGesture = () => {
      unlockAudio();
      if (audioUnlockedRef.current) cleanup();
    };
    for (const evt of events) {
      document.addEventListener(evt, onGesture, { capture: true, passive: true });
    }
    return cleanup;
  }, [audioUnlocked, capabilities.ttsSupported, unlockAudio]);

  useEffect(() => {
    const desired =
      voiceSettings.enabled &&
      voiceSettings.keepScreenAwake &&
      (viewContext.screen === "chat" || viewContext.screen === "subagent") &&
      !isPageHidden();
    if (desired) {
      wakeLockRequestedRef.current = true;
      void engine.setWakeLock(true);
    } else if (wakeLockRequestedRef.current) {
      wakeLockRequestedRef.current = false;
      void engine.setWakeLock(false);
    }
  }, [engine, viewContext.screen, voiceSettings.enabled, voiceSettings.keepScreenAwake]);

  useEffect(() => {
    if (typeof document === "undefined") return;
    const onVisibility = () => {
      if (document.visibilityState === "hidden") {
        clearAutoListenTimer();
        listeningRef.current = false;
        setListening(false);
        setInterimTranscript("");
        engine.abortListening();
        pendingSpeechIdsRef.current.clear();
        activeSpeechIdRef.current = null;
        setSpeaking(false);
        setSpeakingMessageId(null);
        engine.stopSpeaking();
        wakeLockRequestedRef.current = false;
        void engine.setWakeLock(false);
        return;
      }
      const s = voiceSettingsRef.current;
      const v = viewContextRef.current;
      if (s.enabled && s.keepScreenAwake && (v.screen === "chat" || v.screen === "subagent")) {
        wakeLockRequestedRef.current = true;
        void engine.setWakeLock(true);
      }
    };
    document.addEventListener("visibilitychange", onVisibility);
    return () => document.removeEventListener("visibilitychange", onVisibility);
  }, [clearAutoListenTimer, engine]);

  const routeKey = `${viewContext.screen}:${viewContext.activeSessionId ?? ""}:${viewContext.activeSubagentId ?? ""}`;
  useEffect(() => {
    if (prevRouteKeyRef.current === null) {
      prevRouteKeyRef.current = routeKey;
      return;
    }
    if (prevRouteKeyRef.current !== routeKey) {
      prevRouteKeyRef.current = routeKey;
      clearAutoListenTimer();
      listeningRef.current = false;
      setListening(false);
      setInterimTranscript("");
      setStatusHint("");
      engine.abortListening();
      if (voiceSettingsRef.current.announceScope === "active_chat") {
        stopSpeaking();
      }
    }
  }, [clearAutoListenTimer, engine, routeKey, stopSpeaking]);

  useEffect(() => {
    const wasEnabled = prevEnabledRef.current;
    prevEnabledRef.current = voiceSettings.enabled;
    if (wasEnabled && !voiceSettings.enabled) {
      clearAutoListenTimer();
      listeningRef.current = false;
      setListening(false);
      setInterimTranscript("");
      engine.abortListening();
      stopSpeaking();
    }
  }, [clearAutoListenTimer, engine, stopSpeaking, voiceSettings.enabled]);

  useEffect(() => {
    return () => {
      clearAutoListenTimer();
      if (!injectedEngine) {
        engine.dispose();
      }
    };
  }, [clearAutoListenTimer, engine, injectedEngine]);

  const value = useMemo<VoiceRuntimeValue>(
    () => ({
      voiceSettings,
      updateVoiceSettings,
      voiceSettingsModalOpen,
      setVoiceSettingsModalOpen,
      capabilities,
      audioUnlocked,
      speaking,
      speakingMessageId,
      listening,
      interimTranscript,
      statusHint,
      availableVoices,
      unlockAudio,
      clearStatusHint,
      setStatusHint,
      speakMessage,
      speakConfirmation,
      speakPermissionStep,
      replayLastAnnouncement,
      stopSpeaking,
      startListening,
      stopListening,
      testVoice,
      emitVoiceEvents,
      registerActiveMessagesProvider,
      registerAutoListenHandler,
    }),
    [
      voiceSettings,
      updateVoiceSettings,
      voiceSettingsModalOpen,
      capabilities,
      audioUnlocked,
      speaking,
      speakingMessageId,
      listening,
      interimTranscript,
      statusHint,
      availableVoices,
      unlockAudio,
      clearStatusHint,
      speakMessage,
      speakConfirmation,
      speakPermissionStep,
      replayLastAnnouncement,
      stopSpeaking,
      startListening,
      stopListening,
      testVoice,
      emitVoiceEvents,
      registerActiveMessagesProvider,
      registerAutoListenHandler,
    ]
  );

  return <VoiceRuntimeContext.Provider value={value}>{children}</VoiceRuntimeContext.Provider>;
}

export function useVoiceRuntime(): VoiceRuntimeValue {
  const ctx = useContext(VoiceRuntimeContext);
  if (!ctx) {
    throw new Error("useVoiceRuntime must be used inside VoiceRuntimeProvider");
  }
  return ctx;
}
