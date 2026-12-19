import test from "node:test";
import assert from "node:assert/strict";
import { createVoiceEngine, getVoiceCapabilities } from "../src/lib/voiceEngine.ts";
import { DEFAULT_VOICE_SETTINGS } from "../src/lib/voiceSettings.ts";

class FakeUtterance {
  text: string;
  lang = "";
  rate = 1;
  volume = 1;
  voice: unknown = null;
  onstart: (() => void) | null = null;
  onend: (() => void) | null = null;
  onerror: ((e: { error?: string }) => void) | null = null;
  constructor(text: string) {
    this.text = text;
  }
}

function createFakeEnv(secureContext = true) {
  const spoken: FakeUtterance[] = [];
  let cancelCount = 0;
  const recogs: FakeRecognition[] = [];

  class FakeRecognition {
    lang = "";
    continuous = false;
    interimResults = false;
    aborted = false;
    stopped = false;
    onstart: (() => void) | null = null;
    onresult: ((e: unknown) => void) | null = null;
    onerror: ((e: { error?: string }) => void) | null = null;
    onend: (() => void) | null = null;
    constructor() {
      recogs.push(this);
    }
    start() {
      this.onstart?.();
    }
    stop() {
      this.stopped = true;
      this.onend?.();
    }
    abort() {
      this.aborted = true;
      this.onend?.();
    }
  }

  let wakeLockReleased = 0;
  let wakeLockAcquired = 0;
  const win = {
    isSecureContext: secureContext,
    SpeechSynthesisUtterance: FakeUtterance,
    SpeechRecognition: FakeRecognition,
    speechSynthesis: {
      speak(u: FakeUtterance) {
        spoken.push(u);
      },
      cancel() {
        cancelCount += 1;
      },
      resume() {},
      getVoices() {
        return [
          { voiceURI: "v-en", name: "Samantha", lang: "en-US" },
          { voiceURI: "v-vi", name: "Linh", lang: "vi-VN" },
        ];
      },
    },
  };
  const nav = {
    wakeLock: {
      async request() {
        wakeLockAcquired += 1;
        return {
          released: false,
          async release() {
            wakeLockReleased += 1;
          },
        };
      },
    },
  };
  return {
    win,
    nav,
    spoken,
    recogs,
    getCancelCount: () => cancelCount,
    getWakeLockStats: () => ({ acquired: wakeLockAcquired, released: wakeLockReleased }),
  };
}

test("getVoiceCapabilities reflects secureContext and APIs", () => {
  const httpCaps = getVoiceCapabilities(createFakeEnv(false).win, {});
  assert.equal(httpCaps.secureContext, false);
  assert.equal(httpCaps.sttSupported, false);
  assert.equal(httpCaps.ttsSupported, true);
  assert.equal(httpCaps.wakeLockSupported, false);

  const httpsEnv = createFakeEnv(true);
  const httpsCaps = getVoiceCapabilities(httpsEnv.win, httpsEnv.nav);
  assert.equal(httpsCaps.sttSupported, true);
  assert.equal(httpsCaps.wakeLockSupported, true);
});

test("unlockTts speaks a silent space without calling cancel synchronously", () => {
  const env = createFakeEnv(true);
  const engine = createVoiceEngine({ win: env.win, nav: env.nav });
  assert.equal(engine.unlockTts(), true);
  assert.equal(env.spoken.length, 1);
  assert.equal(env.spoken[0].text, " ");
  assert.equal(env.spoken[0].volume, 0);
  assert.equal(env.getCancelCount(), 0);
  engine.dispose();
});

test("watchdog recovers from missing onend and ignores late onend via token", async () => {
  const env = createFakeEnv(true);
  const engine = createVoiceEngine({
    win: env.win,
    nav: env.nav,
    chunkWatchdogMs: () => 25,
  });

  const ended: boolean[] = [];
  const text = `${"a".repeat(160)}. ${"b".repeat(160)}.`;
  engine.enqueueSpeech({
    id: "m1",
    text,
    priority: "normal",
    settings: DEFAULT_VOICE_SETTINGS,
    onEnd: (completed) => ended.push(completed),
  });

  assert.equal(env.spoken.length, 1);
  const staleChunk1 = env.spoken[0];

  await new Promise((r) => setTimeout(r, 45));
  assert.equal(env.spoken.length, 2);

  // Late onend from chunk 1 must NOT advance or finish chunk 2 early.
  staleChunk1.onend?.();
  assert.equal(ended.length, 0);

  env.spoken[1].onend?.();
  assert.deepEqual(ended, [true]);
  engine.dispose();
});

test("high priority preempts normal, enqueueSpeech aborts STT, and startListening cancels TTS", async () => {
  const env = createFakeEnv(true);
  const engine = createVoiceEngine({ win: env.win, nav: env.nav });

  assert.equal(engine.startListening(DEFAULT_VOICE_SETTINGS, {}), true);
  assert.equal(env.recogs.length, 1);

  const normalEnded: boolean[] = [];
  const queuedEnded: boolean[] = [];
  const highEnded: boolean[] = [];

  engine.enqueueSpeech({
    id: "n1",
    text: "Normal first",
    priority: "normal",
    settings: DEFAULT_VOICE_SETTINGS,
    onEnd: (ok) => normalEnded.push(ok),
  });
  assert.equal(env.recogs[0].aborted, true);

  engine.enqueueSpeech({
    id: "n2",
    text: "Normal queued",
    priority: "normal",
    settings: DEFAULT_VOICE_SETTINGS,
    onEnd: (ok) => queuedEnded.push(ok),
  });

  engine.enqueueSpeech({
    id: "h1",
    text: "High urgent",
    priority: "high",
    settings: DEFAULT_VOICE_SETTINGS,
    onEnd: (ok) => highEnded.push(ok),
  });

  assert.deepEqual(normalEnded, [false]);
  assert.deepEqual(queuedEnded, [false]);
  assert.equal(env.spoken[env.spoken.length - 1].text, "High urgent");

  // Barge-in: starting STT cancels active TTS
  assert.equal(engine.startListening(DEFAULT_VOICE_SETTINGS, {}), true);
  assert.deepEqual(highEnded, [false]);

  assert.equal(await engine.setWakeLock(true), true);
  assert.equal(await engine.setWakeLock(false), true);
  assert.deepEqual(env.getWakeLockStats(), { acquired: 1, released: 1 });
  engine.dispose();
});
