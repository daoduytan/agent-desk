import test from "node:test";
import assert from "node:assert/strict";
import { parseVoiceCommand } from "../src/lib/voiceCommands.ts";
import type { PendingPermissionInfo } from "../src/types.ts";

function toolPerm(id: string): PendingPermissionInfo {
  return {
    id,
    sessionId: "s1",
    toolName: "run_command",
    summary: "Run",
    argsJson: "{}",
    createdAt: 0,
  };
}

function questionPerm(id: string): PendingPermissionInfo {
  return {
    id,
    sessionId: "s1",
    toolName: "ask_question",
    summary: "Question",
    argsJson: "{}",
    createdAt: 0,
    questions: [
      {
        question: "Chọn?",
        options: ["A", "(Recommended) B", "C"],
        isMultiSelect: false,
      },
    ],
  };
}

test("global playback commands match accented, unaccented, and English phrases", () => {
  assert.deepEqual(parseVoiceCommand("dừng đọc", { inlinePermissions: [] }), {
    type: "stop_speaking",
  });
  assert.deepEqual(parseVoiceCommand("tat tieng!", { inlinePermissions: [] }), {
    type: "stop_speaking",
  });
  assert.deepEqual(parseVoiceCommand("đọc lại", { inlinePermissions: [] }), {
    type: "replay",
  });
  assert.deepEqual(parseVoiceCommand("repeat", { inlinePermissions: [] }), {
    type: "replay",
  });
});

test("single tool permission supports approve, deny, shortcuts, and guards >4-word sentences", () => {
  const ctx = { inlinePermissions: [toolPerm("p1")] };
  assert.deepEqual(parseVoiceCommand("duyệt", ctx), {
    type: "approve_permission",
    permissionId: "p1",
  });
  assert.deepEqual(parseVoiceCommand("1", ctx), {
    type: "approve_permission",
    permissionId: "p1",
  });
  assert.deepEqual(parseVoiceCommand("bỏ qua", ctx), {
    type: "deny_permission",
    permissionId: "p1",
  });
  assert.deepEqual(parseVoiceCommand("2", ctx), {
    type: "deny_permission",
    permissionId: "p1",
  });
  assert.deepEqual(
    parseVoiceCommand("ok nhưng hãy chạy lại kiểm tra trước khi sửa", ctx),
    {
      type: "dictate_prompt",
      text: "ok nhưng hãy chạy lại kiểm tra trước khi sửa",
    }
  );
});

test("multiple pending permissions return ambiguous_permission for approval commands", () => {
  const ctx = { inlinePermissions: [toolPerm("p1"), toolPerm("p2")] };
  assert.deepEqual(parseVoiceCommand("duyệt", ctx), {
    type: "ambiguous_permission",
    text: "duyệt",
  });
  assert.deepEqual(parseVoiceCommand("1", ctx), {
    type: "ambiguous_permission",
    text: "1",
  });
  assert.deepEqual(parseVoiceCommand("kiểm tra lại giúp tôi file này", ctx), {
    type: "dictate_prompt",
    text: "kiểm tra lại giúp tôi file này",
  });
});

test("question wizard commands handle options, recommended, submit, deny, and custom answers", () => {
  const ctx = { inlinePermissions: [questionPerm("q1")], questionStepIndex: 0 };
  assert.deepEqual(parseVoiceCommand("chọn 2", ctx), {
    type: "select_option",
    permissionId: "q1",
    optionIndex: 1,
  });
  assert.deepEqual(parseVoiceCommand("chọn đề xuất", ctx), {
    type: "select_option",
    permissionId: "q1",
    optionIndex: 1,
  });
  assert.deepEqual(parseVoiceCommand("gửi", ctx), {
    type: "submit_question",
    permissionId: "q1",
  });
  assert.deepEqual(parseVoiceCommand("skip", ctx), {
    type: "deny_permission",
    permissionId: "q1",
  });
  assert.deepEqual(parseVoiceCommand("dùng phương án riêng của tôi", ctx), {
    type: "custom_answer",
    permissionId: "q1",
    text: "dùng phương án riêng của tôi",
  });
});
