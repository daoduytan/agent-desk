export const VOICE_SETTINGS_STORAGE_KEY = "agent_desk_voice_settings_v1";
export const LEGACY_VOICE_SETTINGS_STORAGE_KEY = "agent_manager_voice_settings_v1";

export type VoiceLang = "vi-VN" | "en-US";
export type VoiceInputMode = "tap_to_talk" | "auto_listen";
export type VoiceAnnounceScope = "active_chat" | "all_sessions";
export type VoiceCompletionVerbosity = "short" | "brief" | "full";

export interface VoiceSettings {
  enabled: boolean;
  autoSpeak: boolean;
  completionVerbosity: VoiceCompletionVerbosity;
  announceScope: VoiceAnnounceScope;
  inputMode: VoiceInputMode;
  autoSend: boolean;
  voiceCommands: boolean;
  lang: VoiceLang;
  voiceURI: string;
  rate: number;
  keepScreenAwake: boolean;
}

export const DEFAULT_VOICE_SETTINGS: VoiceSettings = {
  enabled: false,
  autoSpeak: true,
  completionVerbosity: "short",
  announceScope: "all_sessions",
  inputMode: "tap_to_talk",
  autoSend: false,
  voiceCommands: true,
  lang: "vi-VN",
  voiceURI: "",
  rate: 1.05,
  keepScreenAwake: true,
};

const VALID_LANGS: readonly VoiceLang[] = ["vi-VN", "en-US"];
const VALID_INPUT_MODES: readonly VoiceInputMode[] = ["tap_to_talk", "auto_listen"];
const VALID_ANNOUNCE_SCOPES: readonly VoiceAnnounceScope[] = ["active_chat", "all_sessions"];
const VALID_COMPLETION_VERBOSITIES: readonly VoiceCompletionVerbosity[] = ["short", "brief", "full"];
const MIN_RATE = 0.8;
const MAX_RATE = 1.5;

function pickBoolean(value: unknown, fallback: boolean): boolean {
  return typeof value === "boolean" ? value : fallback;
}

function pickEnum<T extends string>(value: unknown, allowed: readonly T[], fallback: T): T {
  return typeof value === "string" && (allowed as readonly string[]).includes(value)
    ? (value as T)
    : fallback;
}

function normalizeRate(value: unknown): number {
  if (typeof value !== "number" || !Number.isFinite(value)) {
    return DEFAULT_VOICE_SETTINGS.rate;
  }
  const clamped = Math.min(MAX_RATE, Math.max(MIN_RATE, value));
  return Math.round(clamped * 100) / 100;
}

function resolveStorage<T extends Pick<Storage, "getItem">>(storage?: T | null): T | Storage | null {
  if (storage !== undefined) {
    return storage;
  }
  try {
    return typeof localStorage !== "undefined" ? localStorage : null;
  } catch {
    return null;
  }
}

export function normalizeVoiceSettings(raw: unknown): VoiceSettings {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
    return { ...DEFAULT_VOICE_SETTINGS };
  }
  const input = raw as Record<string, unknown>;
  return {
    enabled: pickBoolean(input.enabled, DEFAULT_VOICE_SETTINGS.enabled),
    autoSpeak: pickBoolean(input.autoSpeak, DEFAULT_VOICE_SETTINGS.autoSpeak),
    completionVerbosity: pickEnum(
      input.completionVerbosity,
      VALID_COMPLETION_VERBOSITIES,
      DEFAULT_VOICE_SETTINGS.completionVerbosity
    ),
    announceScope: pickEnum(
      input.announceScope,
      VALID_ANNOUNCE_SCOPES,
      DEFAULT_VOICE_SETTINGS.announceScope
    ),
    inputMode: pickEnum(input.inputMode, VALID_INPUT_MODES, DEFAULT_VOICE_SETTINGS.inputMode),
    autoSend: pickBoolean(input.autoSend, DEFAULT_VOICE_SETTINGS.autoSend),
    voiceCommands: pickBoolean(input.voiceCommands, DEFAULT_VOICE_SETTINGS.voiceCommands),
    lang: pickEnum(input.lang, VALID_LANGS, DEFAULT_VOICE_SETTINGS.lang),
    voiceURI: typeof input.voiceURI === "string" ? input.voiceURI : DEFAULT_VOICE_SETTINGS.voiceURI,
    rate: normalizeRate(input.rate),
    keepScreenAwake: pickBoolean(input.keepScreenAwake, DEFAULT_VOICE_SETTINGS.keepScreenAwake),
  };
}

export function loadVoiceSettings(storage?: Pick<Storage, "getItem"> | null): VoiceSettings {
  const target = resolveStorage(storage);
  if (!target) {
    return { ...DEFAULT_VOICE_SETTINGS };
  }
  try {
    const raw =
      target.getItem(VOICE_SETTINGS_STORAGE_KEY) ??
      target.getItem(LEGACY_VOICE_SETTINGS_STORAGE_KEY);
    if (!raw) {
      return { ...DEFAULT_VOICE_SETTINGS };
    }
    return normalizeVoiceSettings(JSON.parse(raw));
  } catch {
    return { ...DEFAULT_VOICE_SETTINGS };
  }
}

export function saveVoiceSettings(
  patch: Partial<VoiceSettings>,
  current?: VoiceSettings,
  storage?: Pick<Storage, "getItem" | "setItem"> | null
): VoiceSettings {
  const target = resolveStorage(storage);
  const base = current ? normalizeVoiceSettings(current) : loadVoiceSettings(target);
  const next = normalizeVoiceSettings({ ...base, ...patch });
  if (target && "setItem" in target) {
    try {
      target.setItem(VOICE_SETTINGS_STORAGE_KEY, JSON.stringify(next));
    } catch {
      // Ignore storage write errors (e.g. private mode or quota exceeded).
    }
  }
  return next;
}
