import test from "node:test";
import assert from "node:assert/strict";
import {
  DEFAULT_VOICE_SETTINGS,
  LEGACY_VOICE_SETTINGS_STORAGE_KEY,
  loadVoiceSettings,
  normalizeVoiceSettings,
  saveVoiceSettings,
  VOICE_SETTINGS_STORAGE_KEY,
} from "../src/lib/voiceSettings.ts";

function createMemoryStorage(initial: Record<string, string> = {}) {
  const map = new Map<string, string>(Object.entries(initial));
  return {
    getItem(key: string) {
      return map.get(key) ?? null;
    },
    setItem(key: string, value: string) {
      map.set(key, value);
    },
  };
}

test("defaults match Stage 5D-1 spec", () => {
  assert.deepEqual(DEFAULT_VOICE_SETTINGS, {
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
  });
});

test("loadVoiceSettings reads legacy key when new key is missing and prefers new key", () => {
  const legacyOnly = createMemoryStorage({
    [LEGACY_VOICE_SETTINGS_STORAGE_KEY]: JSON.stringify({
      enabled: true,
      lang: "en-US",
      rate: 1.25,
    }),
  });
  const fromLegacy = loadVoiceSettings(legacyOnly);
  assert.equal(fromLegacy.enabled, true);
  assert.equal(fromLegacy.lang, "en-US");
  assert.equal(fromLegacy.rate, 1.25);

  const both = createMemoryStorage({
    [LEGACY_VOICE_SETTINGS_STORAGE_KEY]: JSON.stringify({ enabled: true, lang: "en-US" }),
    [VOICE_SETTINGS_STORAGE_KEY]: JSON.stringify({ enabled: false, lang: "vi-VN", rate: 0.9 }),
  });
  const fromNew = loadVoiceSettings(both);
  assert.equal(fromNew.enabled, false);
  assert.equal(fromNew.lang, "vi-VN");
  assert.equal(fromNew.rate, 0.9);
});

test("normalizeVoiceSettings clamps rate, rejects invalid enums, and handles corrupt JSON", () => {
  const low = normalizeVoiceSettings({ rate: 0.2, lang: "fr-FR" });
  assert.equal(low.rate, 0.8);
  assert.equal(low.lang, "vi-VN");

  const high = normalizeVoiceSettings({ rate: 4.0, completionVerbosity: "huge" });
  assert.equal(high.rate, 1.5);
  assert.equal(high.completionVerbosity, "short");

  const storage = createMemoryStorage({ [VOICE_SETTINGS_STORAGE_KEY]: "{bad-json" });
  assert.deepEqual(loadVoiceSettings(storage), DEFAULT_VOICE_SETTINGS);

  const saved = saveVoiceSettings({ enabled: true, rate: 1.126 }, undefined, storage);
  assert.equal(saved.enabled, true);
  assert.equal(saved.rate, 1.13);
  assert.deepEqual(loadVoiceSettings(storage), saved);
});
