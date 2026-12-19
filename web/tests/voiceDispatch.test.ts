import test from "node:test";
import assert from "node:assert/strict";
import {
  appendTranscriptToPrompt,
  dispatchVoiceTranscript,
  MULTI_PERMISSION_VOICE_HINT,
} from "../src/lib/voiceDispatch.ts";
import { DEFAULT_VOICE_SETTINGS, type VoiceSettings } from "../src/lib/voiceSettings.ts";
import type { PendingPermissionInfo } from "../src/types.ts";

function makeToolPerm(id: string): PendingPermissionInfo {
  return {
    id,
    sessionId: "s1",
    toolName: "run_command",
    summary: "run",
    argsJson: "{}",
    createdAt: 0,
  };
}

function makeQuestionPerm(id: string, isMultiSelect = false): PendingPermissionInfo {
  return {
    id,
    sessionId: "s1",
    toolName: "ask_question",
    summary: "Q",
    argsJson: "{}",
    createdAt: 0,
    questions: [
      { question: "Q1?", options: ["A", "B"], isMultiSelect },
      { question: "Q2?", options: ["X", "Y"], isMultiSelect: false },
    ],
  };
}

function makeRuntimeSpy() {
  const calls: string[] = [];
  const hints: string[] = [];
  const confirmations: Array<{ kind: string; optionNumber?: number; waitForConfirm?: boolean; autoListen?: boolean }> = [];
  return {
    calls,
    hints,
    confirmations,
    runtime: {
      stopSpeaking: () => calls.push("stop"),
      replayLastAnnouncement: () => calls.push("replay"),
      speakConfirmation: (
        kind: string,
        detail?: { optionNumber?: number; waitForConfirm?: boolean },
        autoListenAfter?: boolean
      ) => confirmations.push({ kind, ...detail, autoListen: autoListenAfter }),
      setStatusHint: (msg: string) => hints.push(msg),
    },
  };
}

test("appendTranscriptToPrompt handles empty, spaced, and unspaced input", () => {
  assert.equal(appendTranscriptToPrompt("", " xin chào "), "xin chào");
  assert.equal(appendTranscriptToPrompt("/fix ", "lỗi này"), "/fix lỗi này");
  assert.equal(appendTranscriptToPrompt("Sửa", "lỗi này"), "Sửa lỗi này");
});

test("dispatchVoiceTranscript handles voiceCommands off, global playback, and multi-permission ambiguity", () => {
  const dictated: Array<[string, boolean]> = [];
  const spy = makeRuntimeSpy();

  dispatchVoiceTranscript({
    transcript: "duyệt",
    voiceSettings: { ...DEFAULT_VOICE_SETTINGS, voiceCommands: false, autoSend: true },
    inlinePermissions: [makeToolPerm("p1")],
    questionDrafts: {},
    isSubagentView: false,
    runtime: spy.runtime,
    decidePermission: () => spy.calls.push("decide"),
    toggleQuestionOption: () => {},
    setQuestionCustomText: () => {},
    stepQuestion: () => {},
    submitQuestionAnswers: () => {},
    onDictatePrompt: (text, autoSend) => dictated.push([text, autoSend]),
  });
  assert.deepEqual(dictated, [["duyệt", true]]);
  assert.deepEqual(spy.calls, []);

  dispatchVoiceTranscript({
    transcript: "dừng đọc",
    voiceSettings: DEFAULT_VOICE_SETTINGS,
    inlinePermissions: [],
    questionDrafts: {},
    isSubagentView: false,
    runtime: spy.runtime,
    decidePermission: () => {},
    toggleQuestionOption: () => {},
    setQuestionCustomText: () => {},
    stepQuestion: () => {},
    submitQuestionAnswers: () => {},
  });
  assert.deepEqual(spy.calls, ["stop"]);

  dispatchVoiceTranscript({
    transcript: "duyệt",
    voiceSettings: DEFAULT_VOICE_SETTINGS,
    inlinePermissions: [makeToolPerm("p1"), makeToolPerm("p2")],
    questionDrafts: {},
    isSubagentView: false,
    runtime: spy.runtime,
    decidePermission: () => spy.calls.push("decide"),
    toggleQuestionOption: () => {},
    setQuestionCustomText: () => {},
    stepQuestion: () => {},
    submitQuestionAnswers: () => {},
  });
  assert.deepEqual(spy.calls, ["stop"]);
  assert.equal(spy.hints[0], MULTI_PERMISSION_VOICE_HINT);
});

test("dispatchVoiceTranscript drives QuestionWizard single-select autoSend, multi-select, custom answer, and empty submit guard", () => {
  const qPerm = makeQuestionPerm("q1", false);
  const events: string[] = [];
  const spy = makeRuntimeSpy();
  const autoSettings: VoiceSettings = { ...DEFAULT_VOICE_SETTINGS, autoSend: true };

  // Intermediate single-select step advances
  dispatchVoiceTranscript({
    transcript: "chọn 1",
    voiceSettings: autoSettings,
    inlinePermissions: [qPerm],
    questionDrafts: { q1: { stepIndex: 0, answers: {} } },
    isSubagentView: false,
    runtime: spy.runtime,
    decidePermission: () => {},
    toggleQuestionOption: (id, opt) => events.push(`toggle:${id}:${opt}`),
    setQuestionCustomText: () => {},
    stepQuestion: (id, d) => events.push(`step:${id}:${d}`),
    submitQuestionAnswers: (id) => events.push(`submit:${id}`),
  });
  assert.deepEqual(events, ["toggle:q1:A", "step:q1:1"]);
  assert.equal(spy.confirmations[0].kind, "selected_option");
  assert.equal(spy.confirmations[0].autoListen, false);

  // Last step single-select submits
  events.length = 0;
  dispatchVoiceTranscript({
    transcript: "chọn 2",
    voiceSettings: autoSettings,
    inlinePermissions: [qPerm],
    questionDrafts: { q1: { stepIndex: 1, answers: { 0: { selectedOptions: ["A"], customText: "" } } } },
    isSubagentView: false,
    runtime: spy.runtime,
    decidePermission: () => {},
    toggleQuestionOption: (id, opt) => events.push(`toggle:${id}:${opt}`),
    setQuestionCustomText: () => {},
    stepQuestion: (id, d) => events.push(`step:${id}:${d}`),
    submitQuestionAnswers: (id) => events.push(`submit:${id}`),
  });
  assert.deepEqual(events, ["toggle:q1:Y", "submit:q1"]);

  // Multi-select waits for confirm and auto-listens
  events.length = 0;
  spy.confirmations.length = 0;
  dispatchVoiceTranscript({
    transcript: "chọn 1",
    voiceSettings: autoSettings,
    inlinePermissions: [makeQuestionPerm("qm", true)],
    questionDrafts: { qm: { stepIndex: 0, answers: {} } },
    isSubagentView: false,
    runtime: spy.runtime,
    decidePermission: () => {},
    toggleQuestionOption: (id, opt) => events.push(`toggle:${id}:${opt}`),
    setQuestionCustomText: () => {},
    stepQuestion: () => events.push("step"),
    submitQuestionAnswers: () => events.push("submit"),
  });
  assert.deepEqual(events, ["toggle:qm:A"]);
  assert.equal(spy.confirmations[0].waitForConfirm, true);
  assert.equal(spy.confirmations[0].autoListen, true);

  // Empty submit guard
  events.length = 0;
  spy.hints.length = 0;
  dispatchVoiceTranscript({
    transcript: "gửi",
    voiceSettings: DEFAULT_VOICE_SETTINGS,
    inlinePermissions: [qPerm],
    questionDrafts: { q1: { stepIndex: 0, answers: {} } },
    isSubagentView: false,
    runtime: spy.runtime,
    decidePermission: () => {},
    toggleQuestionOption: () => {},
    setQuestionCustomText: () => {},
    stepQuestion: () => events.push("step"),
    submitQuestionAnswers: () => events.push("submit"),
  });
  assert.deepEqual(events, []);
  assert.equal(spy.hints.length, 1);
});
