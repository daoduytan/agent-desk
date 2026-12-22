import test from "node:test";
import assert from "node:assert/strict";
import {
  buildChatStreamItems,
  formatToolStepLabel,
  getExpandableToolOutput,
  isSynthesizedToolContent,
  isToolOnlyMessage,
  shouldRenderMessageContent,
  shouldShowScrollToBottom,
  toolGroupSummaryBadges,
} from "../src/lib/chatStream.ts";
import type { ChatMessage } from "../src/types.ts";

function makeMsg(overrides: Partial<ChatMessage>): ChatMessage {
  return {
    id: overrides.id ?? "m1",
    sessionId: "s1",
    role: overrides.role ?? "assistant",
    content: overrides.content ?? "",
    thinking: overrides.thinking ?? "",
    toolName: overrides.toolName ?? "",
    toolArgs: overrides.toolArgs ?? "",
    model: "",
    stepIndex: overrides.stepIndex ?? 0,
    createdAt: 0,
    isBranchContext: overrides.isBranchContext ?? false,
    attachments: overrides.attachments ?? [],
  };
}

test("isToolOnlyMessage groups tool steps and keeps thinking/attachments visible", () => {
  assert.equal(isToolOnlyMessage(makeMsg({ role: "tool", toolName: "read_file" })), true);
  assert.equal(
    isToolOnlyMessage(makeMsg({ role: "assistant", toolName: "run_command", content: "Running command: ls" })),
    true
  );
  assert.equal(isToolOnlyMessage(makeMsg({ role: "assistant", thinking: "hm", content: "" })), false);
  assert.equal(isToolOnlyMessage(makeMsg({ role: "assistant", content: "Final answer" })), false);
});

test("formatToolStepLabel, getExpandableToolOutput, and toolGroupSummaryBadges", () => {
  const cmd = makeMsg({
    role: "tool",
    toolName: "run_command",
    toolArgs: JSON.stringify({ command: "cargo test", exitCode: 1 }),
    content: "test failed",
  });
  assert.equal(formatToolStepLabel(cmd), "run_command: cargo test (exit 1)");
  assert.equal(getExpandableToolOutput(cmd, formatToolStepLabel(cmd)), "test failed");

  const redundant = makeMsg({ role: "tool", toolName: "read_file", content: "Tool: read_file", toolArgs: '{"Path":"a.rs"}' });
  assert.equal(getExpandableToolOutput(redundant, "read_file: a.rs"), '{"Path":"a.rs"}');

  const steps = [
    makeMsg({ id: "t1", role: "tool", toolName: "read_file" }),
    makeMsg({ id: "t2", role: "tool", toolName: "read_file" }),
    makeMsg({ id: "t3", role: "tool", toolName: "run_command" }),
    makeMsg({ id: "t4", role: "tool", toolName: "grep" }),
    makeMsg({ id: "t5", role: "tool", toolName: "web_search" }),
    makeMsg({ id: "t6", role: "tool", toolName: "extra" }),
  ];
  assert.deepEqual(toolGroupSummaryBadges(steps), [
    ["read_file", 2],
    ["run_command", 1],
    ["grep", 1],
    ["web_search", 1],
  ]);
});

test("buildChatStreamItems inserts BranchDivider and groups consecutive tool steps", () => {
  const msgs = [
    makeMsg({ id: "u0", role: "user", content: "old", isBranchContext: true, stepIndex: 0 }),
    makeMsg({ id: "t1", role: "tool", toolName: "read_file", stepIndex: 1 }),
    makeMsg({ id: "t2", role: "tool", toolName: "run_command", stepIndex: 2 }),
    makeMsg({ id: "a1", role: "assistant", content: "done", stepIndex: 3 }),
  ];
  const items = buildChatStreamItems(msgs, { hasBranchOrigin: true, hasMoreMessages: false });
  assert.deepEqual(
    items.map((it) => it.type),
    ["message", "branch_divider", "tool_group", "message"]
  );
  if (items[2]?.type === "tool_group") {
    assert.equal(items[2].steps.length, 2);
  }
});

test("shouldRenderMessageContent hides synthesized tool duplicate when tool block is shown", () => {
  const cmdMsg = makeMsg({
    role: "assistant",
    thinking: "Checking git diff first",
    toolName: "run_command",
    toolArgs: JSON.stringify({ CommandLine: "git diff -- web/src/components/SessionDetail.tsx" }),
    content: 'Running command: "git diff -- web/src/components/SessionDetail.tsx"',
  });
  assert.equal(isSynthesizedToolContent("run_command", cmdMsg.content), true);
  assert.equal(shouldRenderMessageContent(cmdMsg, false, true), false);
  assert.equal(shouldRenderMessageContent(cmdMsg, false, false), true);
  assert.equal(shouldRenderMessageContent(cmdMsg, true, true), true);

  const namedPrefixMsg = makeMsg({
    role: "assistant",
    thinking: "Reading component",
    toolName: "read_file",
    content: "read_file: SessionDetail.tsx",
  });
  assert.equal(shouldRenderMessageContent(namedPrefixMsg, false, true), false);

  const proseMsg = makeMsg({
    role: "assistant",
    thinking: "Explaining next step",
    toolName: "run_command",
    content: "Checking git diff now:",
  });
  assert.equal(shouldRenderMessageContent(proseMsg, false, true), true);
});

test("shouldShowScrollToBottom respects short streams and threshold", () => {
  assert.equal(shouldShowScrollToBottom(500, 480, 500), false);
  assert.equal(shouldShowScrollToBottom(1000, 500, 500), false);
  assert.equal(shouldShowScrollToBottom(1000, 400, 500), false);
  assert.equal(shouldShowScrollToBottom(1000, 380, 500), true);
});
