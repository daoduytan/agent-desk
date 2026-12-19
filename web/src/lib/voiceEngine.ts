import { splitSpeechChunks } from "./voiceSanitizer.ts";
import type { VoiceLang, VoiceSettings } from "./voiceSettings.ts";

export interface VoiceCapabilities {
  sttSupported: boolean;
  ttsSupported: boolean;
  secureContext: boolean;
  wakeLockSupported: boolean;
}

export interface SpeechQueueItem {
  id: string;
  text: string;
  priority: "normal" | "high";
  messageId?: string;
  autoListenAfter?: boolean;
  settings: VoiceSettings;
  onStart?: () => void;
  onEnd?: (completed: boolean) => void;
  onError?: (reason: string) => void;
}

export interface ListenCallbacks {
  onStart?: () => void;
  onInterim?: (text: string) => void;
  onFinal?: (text: string) => void;
  onEnd?: () => void;
  onError?: (code: string, message: string) => void;
}

export interface VoiceEngine {
  getCapabilities(): VoiceCapabilities;
  unlockTts(): boolean;
  getVoices(lang?: VoiceLang): SpeechSynthesisVoice[];
  onVoicesChanged(cb: () => void): () => void;
  enqueueSpeech(item: SpeechQueueItem): void;
  stopSpeaking(): void;
  startListening(settings: VoiceSettings, callbacks: ListenCallbacks): boolean;
  stopListening(): void;
  abortListening(): void;
  setWakeLock(active: boolean): Promise<boolean>;
  dispose(): void;
}

interface SpeechRecognitionAlternativeLike {
  transcript?: string;
}

interface SpeechRecognitionResultLike {
  isFinal?: boolean;
  0?: SpeechRecognitionAlternativeLike;
}

interface SpeechRecognitionEventLike {
  resultIndex?: number;
  results?: ArrayLike<SpeechRecognitionResultLike>;
}

interface SpeechRecognitionErrorEventLike {
  error?: string;
}

interface SpeechRecognitionLike {
  lang: string;
  continuous: boolean;
  interimResults: boolean;
  onstart: (() => void) | null;
  onresult: ((event: SpeechRecognitionEventLike) => void) | null;
  onerror: ((event: SpeechRecognitionErrorEventLike) => void) | null;
  onend: (() => void) | null;
  start(): void;
  stop(): void;
  abort(): void;
}

interface SpeechUtteranceLike {
  text: string;
  lang: string;
  rate: number;
  volume: number;
  voice: SpeechSynthesisVoice | null;
  onstart: (() => void) | null;
  onend: (() => void) | null;
  onerror: ((event: { error?: string }) => void) | null;
}

interface SpeechSynthesisLike {
  speak(utterance: SpeechUtteranceLike): void;
  cancel(): void;
  resume?: () => void;
  getVoices(): SpeechSynthesisVoice[];
  addEventListener?: (type: string, listener: () => void) => void;
  removeEventListener?: (type: string, listener: () => void) => void;
}

interface WakeLockSentinelLike {
  released?: boolean;
  release(): Promise<void>;
  addEventListener?: (type: string, listener: () => void) => void;
}

interface BrowserWindowLike {
  isSecureContext?: boolean;
  speechSynthesis?: SpeechSynthesisLike;
  SpeechSynthesisUtterance?: new (text: string) => SpeechUtteranceLike;
  SpeechRecognition?: new () => SpeechRecognitionLike;
  webkitSpeechRecognition?: new () => SpeechRecognitionLike;
}

interface BrowserNavigatorLike {
  wakeLock?: {
    request(type: "screen"): Promise<WakeLockSentinelLike>;
  };
}

export interface CreateVoiceEngineDeps {
  win?: unknown;
  nav?: unknown;
  maxQueueSize?: number;
  chunkWatchdogMs?: (chunk: string, rate: number) => number;
}

const DEFAULT_MAX_QUEUE_SIZE = 5;
const MAX_SPEECH_CHUNK_CHARS = 180;

const STT_ERROR_MESSAGES: Record<string, string> = {
  "not-allowed": "Trình duyệt chưa cấp quyền micro. Vui lòng cho phép truy cập micro.",
  "service-not-allowed": "Trình duyệt không cho phép dịch vụ nhận diện giọng nói.",
  "no-speech": "Không nghe thấy giọng nói. Vui lòng thử lại.",
  "audio-capture": "Không tìm thấy micro hoặc micro đang được ứng dụng khác sử dụng.",
  network: "Lỗi mạng khi nhận diện giọng nói. Vui lòng thử lại.",
  aborted: "Đã dừng nghe.",
};

function defaultChunkWatchdogMs(chunk: string, rate: number): number {
  const safeRate = typeof rate === "number" && Number.isFinite(rate) && rate > 0 ? rate : 1;
  return Math.max(4000, Math.ceil((chunk.length / (10 * safeRate)) * 1000) + 4000);
}

function resolveWindow(win?: unknown): BrowserWindowLike | undefined {
  if (win !== undefined) return win as BrowserWindowLike;
  return typeof window !== "undefined" ? (window as unknown as BrowserWindowLike) : undefined;
}

function resolveNavigator(nav?: unknown): BrowserNavigatorLike | undefined {
  if (nav !== undefined) return nav as BrowserNavigatorLike;
  return typeof navigator !== "undefined" ? (navigator as unknown as BrowserNavigatorLike) : undefined;
}

function mapRecognitionError(code: string): string {
  return STT_ERROR_MESSAGES[code] ?? "Không thể nhận diện giọng nói. Vui lòng thử lại.";
}

function scoreVoiceForLang(voice: SpeechSynthesisVoice, lang: VoiceLang): number {
  const targetLang = lang.toLowerCase();
  const targetPrefix = targetLang.split("-")[0];
  const voiceLang = (voice.lang || "").toLowerCase().replace(/_/g, "-");
  const voiceName = (voice.name || "").toLowerCase();

  let score = 0;
  if (voiceLang === targetLang) {
    score += 100;
  } else if (voiceLang === targetPrefix || voiceLang.startsWith(`${targetPrefix}-`)) {
    score += 50;
  }

  if (score > 0 && lang === "vi-VN") {
    if (voiceName.includes("linh")) score += 20;
    if (voiceName.includes("enhanced")) score += 20;
  } else if (score > 0 && lang === "en-US") {
    if (voiceName.includes("samantha") || voiceName.includes("ava")) score += 20;
    if (voiceName.includes("enhanced")) score += 15;
  }

  return score;
}

export function getVoiceCapabilities(win?: unknown, nav?: unknown): VoiceCapabilities {
  const w = resolveWindow(win);
  const n = resolveNavigator(nav);
  const secureContext = Boolean(w?.isSecureContext);
  const sttSupported = Boolean(secureContext && (w?.SpeechRecognition || w?.webkitSpeechRecognition));
  const ttsSupported = Boolean(w?.speechSynthesis && w?.SpeechSynthesisUtterance);
  const wakeLockSupported = Boolean(n?.wakeLock && typeof n.wakeLock.request === "function");
  return { sttSupported, ttsSupported, secureContext, wakeLockSupported };
}

interface ActiveSpeechState {
  item: SpeechQueueItem;
  chunks: string[];
  chunkIndex: number;
  started: boolean;
  token: number;
  watchdogId: ReturnType<typeof setTimeout> | null;
}

interface ActiveRecognitionState {
  recog: SpeechRecognitionLike;
  callbacks: ListenCallbacks;
  token: number;
  ended: boolean;
}

export function createVoiceEngine(deps?: CreateVoiceEngineDeps): VoiceEngine {
  const win = resolveWindow(deps?.win);
  const nav = resolveNavigator(deps?.nav);
  const maxQueueSize = Math.max(1, Math.floor(deps?.maxQueueSize ?? DEFAULT_MAX_QUEUE_SIZE));
  const computeWatchdogMs = deps?.chunkWatchdogMs ?? defaultChunkWatchdogMs;

  const queue: SpeechQueueItem[] = [];
  let activeSpeech: ActiveSpeechState | null = null;
  let speechTokenCounter = 0;

  let activeRecognition: ActiveRecognitionState | null = null;
  let recogTokenCounter = 0;

  let wakeLockSentinel: WakeLockSentinelLike | null = null;
  let wakeLockReqCounter = 0;

  const voicesChangedListeners = new Set<() => void>();
  let disposed = false;

  function getCapabilities(): VoiceCapabilities {
    return getVoiceCapabilities(win, nav);
  }

  function clearWatchdog(state: ActiveSpeechState | null): void {
    if (state?.watchdogId !== null && state?.watchdogId !== undefined) {
      clearTimeout(state.watchdogId);
      state.watchdogId = null;
    }
  }

  function getVoices(lang?: VoiceLang): SpeechSynthesisVoice[] {
    const synth = win?.speechSynthesis;
    if (!synth || typeof synth.getVoices !== "function") return [];
    let rawVoices: SpeechSynthesisVoice[];
    try {
      rawVoices = synth.getVoices() ?? [];
    } catch {
      return [];
    }
    const copy = [...rawVoices];
    if (!lang) return copy;
    return copy.sort((a, b) => scoreVoiceForLang(b, lang) - scoreVoiceForLang(a, lang));
  }

  function pickVoice(settings: VoiceSettings): SpeechSynthesisVoice | null {
    const voices = getVoices(settings.lang);
    if (voices.length === 0) return null;
    if (settings.voiceURI) {
      const exact = voices.find((v) => v.voiceURI === settings.voiceURI);
      if (exact) return exact;
    }
    const best = voices[0];
    return scoreVoiceForLang(best, settings.lang) > 0 ? best : null;
  }

  function cancelBrowserSpeech(): void {
    try {
      win?.speechSynthesis?.cancel();
    } catch {
      // Ignore browser cancel errors.
    }
  }

  function drainQueue(): void {
    if (disposed || activeSpeech || queue.length === 0) return;
    const next = queue.shift();
    if (!next) return;
    startSpeechItem(next);
  }

  function speakCurrentChunk(): void {
    if (!activeSpeech || disposed) return;
    const synth = win?.speechSynthesis;
    const UtteranceCtor = win?.SpeechSynthesisUtterance;
    if (!synth || !UtteranceCtor) {
      const failed = activeSpeech;
      activeSpeech = null;
      failed.item.onError?.("tts-unsupported");
      failed.item.onEnd?.(false);
      return;
    }

    const chunk = activeSpeech.chunks[activeSpeech.chunkIndex];
    const chunkToken = ++speechTokenCounter;
    activeSpeech.token = chunkToken;

    const utterance = new UtteranceCtor(chunk);
    utterance.lang = activeSpeech.item.settings.lang;
    utterance.rate = activeSpeech.item.settings.rate;
    const voice = pickVoice(activeSpeech.item.settings);
    if (voice) utterance.voice = voice;

    const finishChunk = (
      kind: "end" | "watchdog" | "interrupted" | "error",
      errorReason?: string
    ): void => {
      if (!activeSpeech || activeSpeech.token !== chunkToken) return;
      activeSpeech.token = ++speechTokenCounter;
      clearWatchdog(activeSpeech);

      if (kind === "interrupted") {
        const finished = activeSpeech;
        activeSpeech = null;
        finished.item.onEnd?.(false);
        drainQueue();
        return;
      }

      if (kind === "error") {
        const finished = activeSpeech;
        activeSpeech = null;
        finished.item.onError?.(errorReason ?? "speech-error");
        finished.item.onEnd?.(false);
        drainQueue();
        return;
      }

      if (kind === "watchdog") {
        cancelBrowserSpeech();
      }

      activeSpeech.chunkIndex += 1;
      if (activeSpeech.chunkIndex < activeSpeech.chunks.length) {
        speakCurrentChunk();
      } else {
        const finished = activeSpeech;
        activeSpeech = null;
        finished.item.onEnd?.(true);
        drainQueue();
      }
    };

    utterance.onstart = () => {
      if (!activeSpeech || activeSpeech.token !== chunkToken) return;
      if (!activeSpeech.started) {
        activeSpeech.started = true;
        activeSpeech.item.onStart?.();
      }
    };

    utterance.onend = () => {
      finishChunk("end");
    };

    utterance.onerror = (event) => {
      if (!activeSpeech || activeSpeech.token !== chunkToken) return;
      const reason = typeof event?.error === "string" ? event.error : "speech-error";
      if (reason === "canceled" || reason === "interrupted") {
        finishChunk("interrupted");
        return;
      }
      finishChunk("error", reason);
    };

    const watchdogMs = computeWatchdogMs(chunk, activeSpeech.item.settings.rate);
    activeSpeech.watchdogId = setTimeout(() => {
      finishChunk("watchdog");
    }, watchdogMs);

    try {
      try {
        synth.resume?.();
      } catch {
        // Ignore resume errors.
      }
      synth.speak(utterance);
    } catch (err) {
      finishChunk("error", err instanceof Error ? err.message : "speak-failed");
    }
  }

  function cancelActiveSpeech(): SpeechQueueItem | null {
    if (!activeSpeech) return null;
    speechTokenCounter += 1;
    clearWatchdog(activeSpeech);
    const prev = activeSpeech;
    activeSpeech = null;
    cancelBrowserSpeech();
    return prev.item;
  }

  function abortListening(): void {
    if (!activeRecognition) return;
    const current = activeRecognition;
    activeRecognition = null;
    recogTokenCounter += 1;

    try {
      current.recog.abort();
    } catch {
      // Ignore abort errors.
    }

    if (!current.ended) {
      current.ended = true;
      current.callbacks.onEnd?.();
    }
  }

  function startSpeechItem(item: SpeechQueueItem, precomputedChunks?: string[]): void {
    if (disposed) {
      item.onEnd?.(false);
      return;
    }
    abortListening();
    if (disposed) {
      item.onEnd?.(false);
      return;
    }
    if (activeSpeech) {
      queue.unshift(item);
      return;
    }

    const chunks = precomputedChunks ?? splitSpeechChunks(item.text, MAX_SPEECH_CHUNK_CHARS);
    if (chunks.length === 0) {
      item.onEnd?.(true);
      drainQueue();
      return;
    }

    activeSpeech = {
      item,
      chunks,
      chunkIndex: 0,
      started: false,
      token: 0,
      watchdogId: null,
    };
    speakCurrentChunk();
  }

  function stopListening(): void {
    if (!activeRecognition) return;
    const current = activeRecognition;
    try {
      current.recog.stop();
    } catch {
      if (activeRecognition === current) {
        activeRecognition = null;
        recogTokenCounter += 1;
        if (!current.ended) {
          current.ended = true;
          current.callbacks.onEnd?.();
        }
      }
    }
  }

  function stopSpeaking(): void {
    speechTokenCounter += 1;
    clearWatchdog(activeSpeech);
    const prevActive = activeSpeech;
    activeSpeech = null;
    const dropped = queue.splice(0, queue.length);

    if (getCapabilities().ttsSupported) {
      cancelBrowserSpeech();
    }
    prevActive?.item.onEnd?.(false);
    for (const item of dropped) {
      item.onEnd?.(false);
    }
  }

  function enqueueSpeech(item: SpeechQueueItem): void {
    if (disposed) {
      item.onEnd?.(false);
      return;
    }

    abortListening();
    if (disposed) {
      item.onEnd?.(false);
      return;
    }

    if (!getCapabilities().ttsSupported) {
      item.onError?.("tts-unsupported");
      item.onEnd?.(false);
      return;
    }

    const chunks = splitSpeechChunks(item.text, MAX_SPEECH_CHUNK_CHARS);
    if (chunks.length === 0) {
      item.onEnd?.(true);
      return;
    }

    const queueBehindActiveHigh = (): void => {
      while (queue.length >= maxQueueSize) {
        const evicted = queue.shift();
        evicted?.onEnd?.(false);
        if (disposed) {
          item.onEnd?.(false);
          return;
        }
        if (!activeSpeech) break;
      }
      if (!activeSpeech) {
        startSpeechItem(item, chunks);
        return;
      }
      queue.push(item);
    };

    if (item.priority === "high") {
      const droppedNormals: SpeechQueueItem[] = [];
      for (let i = queue.length - 1; i >= 0; i -= 1) {
        if (queue[i].priority === "normal") {
          droppedNormals.unshift(...queue.splice(i, 1));
        }
      }
      if (activeSpeech && activeSpeech.item.priority === "normal") {
        const preempted = cancelActiveSpeech();
        preempted?.onEnd?.(false);
      }
      for (const dropped of droppedNormals) {
        dropped.onEnd?.(false);
      }
      if (disposed) {
        item.onEnd?.(false);
        return;
      }
      if (activeSpeech) {
        if (activeSpeech.item.priority === "normal") {
          const reentrantNormal = cancelActiveSpeech();
          reentrantNormal?.onEnd?.(false);
          if (disposed) {
            item.onEnd?.(false);
            return;
          }
          if (activeSpeech) {
            queueBehindActiveHigh();
            return;
          }
          startSpeechItem(item, chunks);
          return;
        }
        queueBehindActiveHigh();
        return;
      }
      startSpeechItem(item, chunks);
      return;
    }

    if (activeSpeech) {
      while (queue.length >= maxQueueSize) {
        const oldestNormalIdx = queue.findIndex((queued) => queued.priority === "normal");
        if (oldestNormalIdx === -1) {
          item.onEnd?.(false);
          return;
        }
        const [evicted] = queue.splice(oldestNormalIdx, 1);
        evicted?.onEnd?.(false);
        if (disposed) {
          item.onEnd?.(false);
          return;
        }
        if (!activeSpeech) break;
      }
      if (!activeSpeech) {
        startSpeechItem(item, chunks);
        return;
      }
      queue.push(item);
      return;
    }

    startSpeechItem(item, chunks);
  }

  function unlockTts(): boolean {
    if (disposed) return false;
    const synth = win?.speechSynthesis;
    const UtteranceCtor = win?.SpeechSynthesisUtterance;
    if (!synth || !UtteranceCtor) return false;
    if (activeSpeech !== null) return true;
    try {
      // iOS Safari needs a non-empty utterance without synchronous cancel() to unlock audio.
      const silent = new UtteranceCtor(" ");
      silent.volume = 0;
      silent.rate = 10;
      try {
        synth.resume?.();
      } catch {
        // Ignore resume errors.
      }
      synth.speak(silent);
      return true;
    } catch {
      return false;
    }
  }

  function onVoicesChanged(cb: () => void): () => void {
    if (disposed) return () => {};
    const synth = win?.speechSynthesis;
    if (!synth || typeof synth.addEventListener !== "function") return () => {};
    voicesChangedListeners.add(cb);
    synth.addEventListener("voiceschanged", cb);
    return () => {
      voicesChangedListeners.delete(cb);
      synth.removeEventListener?.("voiceschanged", cb);
    };
  }

  function startListening(settings: VoiceSettings, callbacks: ListenCallbacks): boolean {
    if (disposed) return false;
    if (!getCapabilities().sttSupported) {
      callbacks.onError?.(
        "stt-unsupported",
        "Trình duyệt hoặc kết nối hiện tại không hỗ trợ nhận diện giọng nói."
      );
      return false;
    }

    stopSpeaking();
    abortListening();
    if (disposed) return false;

    const RecogCtor = win?.SpeechRecognition || win?.webkitSpeechRecognition;
    if (!RecogCtor) {
      callbacks.onError?.("stt-unsupported", "Trình duyệt không hỗ trợ nhận diện giọng nói.");
      return false;
    }

    const recog = new RecogCtor();
    recog.continuous = false;
    recog.interimResults = true;
    recog.lang = settings.lang;

    const token = ++recogTokenCounter;
    const state: ActiveRecognitionState = {
      recog,
      callbacks,
      token,
      ended: false,
    };
    activeRecognition = state;

    recog.onstart = () => {
      if (!activeRecognition || activeRecognition.token !== token) return;
      callbacks.onStart?.();
    };

    recog.onresult = (event) => {
      if (!activeRecognition || activeRecognition.token !== token) return;
      const results = event?.results;
      if (!results) return;
      const startIdx = typeof event.resultIndex === "number" ? event.resultIndex : 0;
      const interimParts: string[] = [];
      const finalParts: string[] = [];
      for (let i = startIdx; i < results.length; i += 1) {
        const entry = results[i];
        const transcript = entry?.[0]?.transcript;
        if (typeof transcript !== "string") continue;
        const trimmed = transcript.trim();
        if (!trimmed) continue;
        if (entry.isFinal) {
          finalParts.push(trimmed);
        } else {
          interimParts.push(trimmed);
        }
      }
      const interim = interimParts.join(" ");
      if (interim) callbacks.onInterim?.(interim);
      const finalText = finalParts.join(" ");
      if (finalText) callbacks.onFinal?.(finalText);
    };

    recog.onerror = (event) => {
      if (!activeRecognition || activeRecognition.token !== token) return;
      const code = typeof event?.error === "string" ? event.error : "unknown";
      callbacks.onError?.(code, mapRecognitionError(code));
    };

    recog.onend = () => {
      if (!activeRecognition || activeRecognition.token !== token || activeRecognition.ended) {
        return;
      }
      activeRecognition.ended = true;
      activeRecognition = null;
      callbacks.onEnd?.();
    };

    try {
      recog.start();
      return true;
    } catch {
      if (activeRecognition?.token === token) {
        activeRecognition = null;
      }
      callbacks.onError?.("start-failed", "Không thể khởi động micro.");
      return false;
    }
  }

  async function setWakeLock(active: boolean): Promise<boolean> {
    const reqId = ++wakeLockReqCounter;
    if (!active) {
      const current = wakeLockSentinel;
      wakeLockSentinel = null;
      if (!current) return true;
      try {
        await current.release();
        return true;
      } catch {
        return false;
      }
    }

    if (disposed || !getCapabilities().wakeLockSupported || !nav?.wakeLock) {
      return false;
    }
    if (wakeLockSentinel && !wakeLockSentinel.released) {
      return true;
    }
    try {
      const sentinel = await nav.wakeLock.request("screen");
      if (disposed || reqId !== wakeLockReqCounter) {
        await sentinel.release().catch(() => {});
        return false;
      }
      wakeLockSentinel = sentinel;
      sentinel.addEventListener?.("release", () => {
        if (wakeLockSentinel === sentinel) {
          wakeLockSentinel = null;
        }
      });
      return true;
    } catch {
      return false;
    }
  }

  function dispose(): void {
    if (disposed) return;
    disposed = true;
    abortListening();
    stopSpeaking();
    void setWakeLock(false);
    const synth = win?.speechSynthesis;
    if (synth?.removeEventListener) {
      for (const cb of voicesChangedListeners) {
        synth.removeEventListener("voiceschanged", cb);
      }
    }
    voicesChangedListeners.clear();
  }

  return {
    getCapabilities,
    unlockTts,
    getVoices,
    onVoicesChanged,
    enqueueSpeech,
    stopSpeaking,
    startListening,
    stopListening,
    abortListening,
    setWakeLock,
    dispose,
  };
}
