import assert from "node:assert/strict";
import test from "node:test";
import type { ChatMessage, Session } from "../src/types.ts";
import {
  estimateSessionContextUsage,
  estimateTextTokens,
  formatContextUsageBadge,
  formatContextUsageBreakdown,
  formatTokenCount,
  lookupModelContextWindow,
  resolveSessionContextUsage,
} from "../src/lib/contextUsage.ts";

function makeMessage(overrides: Partial<ChatMessage>): ChatMessage {
  return {
    id: "m1",
    sessionId: "s1",
    stepIndex: 0,
    role: "user",
    content: "",
    attachments: [],
    thinking: "",
    toolName: "",
    toolArgs: "",
    agentType: null,
    model: "",
    isBranchContext: false,
    createdAt: 0,
    ...overrides,
  };
}

function makeSession(overrides: Partial<Session> = {}): Session {
  return {
    id: "s1",
    nodeId: "",
    agentType: "antigravity",
    workspacePath: "/tmp/ws",
    projectName: "ws",
    title: "Test",
    status: "idle",
    summary: "",
    activity: "",
    parentSessionId: "",
    labelIds: [],
    groupId: "",
    pinnedAt: null,
    lifecycleState: "active",
    model: "claude-sonnet-4",
    isMultiAgent: false,
    lastCompletedAt: null,
    updatedAt: 0,
    ...overrides,
  };
}

test("estimateTextTokens counts Unicode denser than ASCII", () => {
  assert.equal(estimateTextTokens(""), 0);
  assert.equal(estimateTextTokens("   \n\t "), 0);
  const ascii = estimateTextTokens("a".repeat(40));
  const vi = estimateTextTokens("ệ".repeat(40));
  assert.equal(ascii, 10);
  assert.equal(vi, 20);
  assert.ok(vi > ascii);
});

test("estimateSessionContextUsage buckets roles, thinking, tools, and attachments", () => {
  const usage = estimateSessionContextUsage(
    [
      makeMessage({
        role: "user",
        content: "12345678",
        attachments: [
          {
            id: "a1",
            kind: "image",
            name: "diagram.png",
            relPath: "diagram.png",
            mimeType: "image/png",
            sizeBytes: 10,
            isImage: true,
          },
        ],
      }),
      makeMessage({
        role: "assistant",
        content: "abcdefgh",
        thinking: "1234",
        toolName: "read",
        toolArgs: "abcdefgh",
      }),
    ],
    "claude-sonnet-4"
  );
  assert.equal(usage.source, "estimated");
  assert.equal(usage.inputTokens, 2 + 3 + 256 + 1 + 2);
  assert.equal(usage.outputTokens, 2);
  assert.equal(usage.reasoningTokens, 1);
  assert.equal(usage.totalTokens, 267);
  assert.equal(usage.contextWindowLimit, 200_000);
});

test("lookupModelContextWindow and formatting helpers match Rust core", () => {
  assert.equal(lookupModelContextWindow("claude-sonnet-4"), 200_000);
  assert.equal(lookupModelContextWindow("gemini-2.5-pro"), 1_000_000);
  assert.equal(lookupModelContextWindow("gpt-5-codex"), 400_000);
  assert.equal(lookupModelContextWindow("unknown-model"), undefined);

  assert.equal(formatTokenCount(0), "0");
  assert.equal(formatTokenCount(850), "850");
  assert.equal(formatTokenCount(42_100), "42.1k");
  assert.equal(formatTokenCount(200_000), "200k");
  assert.equal(formatTokenCount(1_000_000), "1M");

  assert.equal(
    formatContextUsageBadge({
      source: "estimated",
      inputTokens: 18_400,
      outputTokens: 0,
      reasoningTokens: 0,
      cacheReadTokens: 0,
      totalTokens: 18_400,
    }),
    "~18.4k"
  );
  assert.equal(
    formatContextUsageBadge({
      source: "exact",
      inputTokens: 42_100,
      outputTokens: 0,
      reasoningTokens: 0,
      cacheReadTokens: 0,
      totalTokens: 42_100,
      contextWindowLimit: 200_000,
    }),
    "42.1k / 200k"
  );
});

test("resolveSessionContextUsage prefers exact usage over local estimate", () => {
  const msgs = [makeMessage({ role: "user", content: "a".repeat(400) })];
  const est = resolveSessionContextUsage(makeSession(), msgs);
  assert.equal(est?.source, "estimated");
  assert.equal(est?.totalTokens, 100);

  const exact = {
    source: "exact" as const,
    inputTokens: 1200,
    outputTokens: 300,
    reasoningTokens: 50,
    cacheReadTokens: 400,
    totalTokens: 1550,
    contextWindowLimit: 200_000,
  };
  const resolved = resolveSessionContextUsage(
    makeSession({ contextUsage: exact }),
    msgs
  );
  assert.deepEqual(resolved, exact);

  const breakdown = formatContextUsageBreakdown(exact);
  assert.match(breakdown, /Exact/);
  assert.match(breakdown, /1\.2k/);
  assert.match(breakdown, /300/);
  assert.match(breakdown, /50/);
  assert.match(breakdown, /400/);
});
