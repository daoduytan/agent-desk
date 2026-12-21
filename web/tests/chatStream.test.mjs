import test from "node:test";
import assert from "node:assert/strict";
import {
  buildChatStreamItems,
  isSubagentLaunchOnlyMessage,
  shouldHideRedundantSubagentToolBlock,
} from "../src/lib/chatStream.ts";

function makeMsg(overrides = {}) {
  return {
    id: overrides.id ?? "m1",
    sessionId: "s1",
    stepIndex: overrides.stepIndex ?? 0,
    role: overrides.role ?? "assistant",
    content: overrides.content ?? "",
    attachments: overrides.attachments ?? [],
    thinking: overrides.thinking ?? "",
    toolName: overrides.toolName ?? "",
    toolArgs: overrides.toolArgs ?? "",
    agentType: overrides.agentType ?? "antigravity",
    model: overrides.model ?? "",
    isBranchContext: overrides.isBranchContext ?? false,
    createdAt: overrides.createdAt ?? 0,
    ...(overrides.spawnedSubagents !== undefined
      ? { spawnedSubagents: overrides.spawnedSubagents }
      : {}),
  };
}

function makeSub(overrides = {}) {
  return {
    id: overrides.id ?? "sub-1",
    parentId: "s1",
    name: overrides.name ?? "Worker",
    role: overrides.role ?? "",
    status: overrides.status ?? "idle",
    summary: overrides.summary ?? "",
    activity: overrides.activity ?? "",
    nestingDepth: overrides.nestingDepth ?? 1,
    hasPendingPermission: overrides.hasPendingPermission ?? false,
    updatedAt: overrides.updatedAt ?? 100,
    ...(overrides.parentStepIndex !== undefined
      ? { parentStepIndex: overrides.parentStepIndex }
      : {}),
    ...(overrides.spawnOrder !== undefined
      ? { spawnOrder: overrides.spawnOrder }
      : {}),
  };
}

test("1. pure invoke_subagent step with case-insensitive UUID match emits subagent_group with no fallback duplicate", () => {
  const upperId = "AAAA-1111-BBBB-2222";
  const lowerId = "aaaa-1111-bbbb-2222";
  const messages = [
    makeMsg({ id: "u1", role: "user", content: "Inspect repo", stepIndex: 1 }),
    makeMsg({
      id: "l1",
      role: "tool",
      toolName: "INVOKE_SUBAGENT",
      content: "Tool: INVOKE_SUBAGENT",
      stepIndex: 2,
      spawnedSubagents: [{ id: lowerId, name: "Codebase Researcher", role: "research" }],
    }),
    makeMsg({ id: "a1", role: "assistant", content: "Done.", stepIndex: 3 }),
  ];
  const subagents = [
    makeSub({
      id: upperId,
      name: "Codebase Researcher",
      role: "research",
      status: "running",
      activity: "Reading src/",
      parentStepIndex: 2,
      spawnOrder: 0,
    }),
  ];

  assert.equal(isSubagentLaunchOnlyMessage(messages[1]), true);
  assert.equal(shouldHideRedundantSubagentToolBlock(messages[1]), true);

  const items = buildChatStreamItems(messages, { subagents });
  assert.deepEqual(
    items.map((it) => it.type),
    ["message", "subagent_group", "message"]
  );
  assert.equal(items[1].type, "subagent_group");
  assert.equal(items[1].items.length, 1);
  assert.equal(items[1].items[0].id, upperId);
  assert.equal(items[1].items[0].isLive, true);
  assert.equal(items[1].items[0].status, "running");
  assert.equal(items[1].items[0].activity, "Reading src/");
  assert.equal(items.some((it) => it.type === "subagents_fallback"), false);
});

test("2. mixed read_file + spawnedSubagents step emits tool_group then subagent_group", () => {
  const messages = [
    makeMsg({
      id: "m-mixed",
      role: "tool",
      toolName: "read_file",
      content: "Tool: read_file",
      stepIndex: 5,
      spawnedSubagents: [{ id: "sub-hist", name: "Old Researcher", role: "research" }],
    }),
  ];

  assert.equal(isSubagentLaunchOnlyMessage(messages[0]), false);
  assert.equal(shouldHideRedundantSubagentToolBlock(messages[0]), false);

  const items = buildChatStreamItems(messages, { subagents: [] });
  assert.deepEqual(
    items.map((it) => it.type),
    ["tool_group", "subagent_group"]
  );
  assert.equal(items[0].steps[0].id, "m-mixed");
  assert.equal(items[1].items[0].id, "sub-hist");
  assert.equal(items[1].items[0].name, "Old Researcher");
  assert.equal(items[1].items[0].role, "research");
  assert.equal(items[1].items[0].status, "idle");
  assert.equal(items[1].items[0].isLive, false);
});

test("3. prose + invoke_subagent step emits message (hiding redundant tool block) then subagent_group", () => {
  const messages = [
    makeMsg({
      id: "m-prose",
      role: "assistant",
      toolName: "invoke_subagent",
      content: "I will delegate this audit.",
      stepIndex: 6,
      spawnedSubagents: [{ id: "sub-audit", name: "Auditor", role: "review" }],
    }),
  ];
  const subagents = [
    makeSub({ id: "sub-audit", name: "Auditor", role: "review", status: "idle", parentStepIndex: 6 }),
  ];

  assert.equal(isSubagentLaunchOnlyMessage(messages[0]), false);
  assert.equal(shouldHideRedundantSubagentToolBlock(messages[0]), true);

  const items = buildChatStreamItems(messages, { subagents });
  assert.deepEqual(
    items.map((it) => it.type),
    ["message", "subagent_group"]
  );
  assert.equal(items[0].message.id, "m-prose");
  assert.equal(items[1].items[0].id, "sub-audit");
});

test("4. mid-flight invoke_subagent with empty spawnedSubagents stays in tool_group", () => {
  const messages = [
    makeMsg({
      id: "m-mid",
      role: "tool",
      toolName: "invoke_subagent",
      content: "Tool: invoke_subagent",
      stepIndex: 7,
      spawnedSubagents: [],
    }),
  ];

  assert.equal(isSubagentLaunchOnlyMessage(messages[0]), false);
  assert.equal(shouldHideRedundantSubagentToolBlock(messages[0]), false);

  const items = buildChatStreamItems(messages, { subagents: [] });
  assert.deepEqual(
    items.map((it) => it.type),
    ["tool_group"]
  );
  assert.equal(items[0].steps[0].id, "m-mid");
});

test("5. gap-anchored subagent between steps 11 and 14 emits subagent_group between them with no fallback duplicate", () => {
  const messages = [
    makeMsg({ id: "m11", role: "assistant", content: "Step 11", stepIndex: 11 }),
    makeMsg({ id: "m14", role: "assistant", content: "Step 14", stepIndex: 14 }),
  ];
  const subagents = [
    makeSub({
      id: "sub-gap-2",
      name: "Gap Second",
      status: "idle",
      parentStepIndex: 12,
      spawnOrder: 1,
    }),
    makeSub({
      id: "sub-gap-1",
      name: "Gap First",
      status: "running",
      parentStepIndex: 12,
      spawnOrder: 0,
    }),
    makeSub({
      id: "sub-tail",
      name: "Trailing",
      status: "idle",
      parentStepIndex: 18,
      spawnOrder: 0,
    }),
  ];

  const items = buildChatStreamItems(messages, { subagents });
  assert.deepEqual(
    items.map((it) => it.type),
    ["message", "subagent_group", "message", "subagent_group"]
  );
  assert.equal(items[0].message.id, "m11");
  assert.deepEqual(
    items[1].items.map((s) => s.id),
    ["sub-gap-1", "sub-gap-2"]
  );
  assert.equal(items[2].message.id, "m14");
  assert.deepEqual(
    items[3].items.map((s) => s.id),
    ["sub-tail"]
  );
  assert.equal(items.some((it) => it.type === "subagents_fallback"), false);
});

test("6. branch-context message is skipped for anchoring and firstVisibleStep", () => {
  const messages = [
    makeMsg({
      id: "ctx-1",
      role: "tool",
      toolName: "invoke_subagent",
      content: "Tool: invoke_subagent",
      isBranchContext: true,
      stepIndex: -1,
      spawnedSubagents: [{ id: "sub-src", name: "Source Sub", role: "research" }],
    }),
    makeMsg({
      id: "m10",
      role: "assistant",
      content: "New branch turn",
      stepIndex: 10,
    }),
  ];
  const subagents = [
    makeSub({ id: "sub-old-done", name: "Old Done", status: "idle", parentStepIndex: 5 }),
  ];

  assert.equal(isSubagentLaunchOnlyMessage(messages[0]), false);
  assert.equal(shouldHideRedundantSubagentToolBlock(messages[0]), false);

  const items = buildChatStreamItems(messages, {
    hasBranchOrigin: true,
    hasMoreMessages: false,
    subagents,
  });
  // ctx-1 stays a tool_group above branch_divider; sub-old-done (step 5 < firstVisibleStep 10) is excluded
  assert.deepEqual(
    items.map((it) => it.type),
    ["tool_group", "branch_divider", "message"]
  );
  assert.equal(items.some((it) => it.type === "subagent_group"), false);
  assert.equal(items.some((it) => it.type === "subagents_fallback"), false);
});

test("7. pagination excludes finished older subagents and includes active older and unanchored subagents in fallback", () => {
  const messages = [
    makeMsg({ id: "m20", role: "assistant", content: "Visible page start", stepIndex: 20 }),
  ];
  const subagents = [
    makeSub({ id: "done-older", name: "Done Older", status: "idle", parentStepIndex: 5 }),
    makeSub({ id: "run-older", name: "Active Older", status: "running", parentStepIndex: 6 }),
    makeSub({ id: "perm-older", name: "Perm Older", status: "idle", hasPendingPermission: true, parentStepIndex: 7 }),
    makeSub({ id: "unanchored-done", name: "Unanchored Done", status: "idle" }),
  ];

  const items = buildChatStreamItems(messages, {
    hasMoreMessages: true,
    subagents,
  });
  assert.deepEqual(
    items.map((it) => it.type),
    ["message", "subagents_fallback"]
  );
  assert.deepEqual(
    items[1].subagents.map((s) => s.id),
    ["run-older", "perm-older", "unanchored-done"]
  );
});

test("8. empty messages with non-empty subagents emits [subagents_fallback]", () => {
  const subagents = [
    makeSub({ id: "sub-1", name: "Done One", status: "idle", parentStepIndex: 2 }),
    makeSub({ id: "sub-2", name: "Active Two", status: "running" }),
  ];

  const items = buildChatStreamItems([], { subagents });
  assert.deepEqual(
    items.map((it) => it.type),
    ["subagents_fallback"]
  );
  assert.deepEqual(
    items[0].subagents.map((s) => s.id),
    ["sub-1", "sub-2"]
  );
});

test("9. isSubagentView: true emits neither subagent_group nor subagents_fallback", () => {
  const messages = [
    makeMsg({
      id: "m1",
      role: "tool",
      toolName: "invoke_subagent",
      content: "Tool: invoke_subagent",
      stepIndex: 1,
      spawnedSubagents: [{ id: "sub-nested", name: "Nested", role: "worker" }],
    }),
  ];
  const subagents = [
    makeSub({ id: "sub-nested", name: "Nested", status: "running", parentStepIndex: 1 }),
    makeSub({ id: "sub-other", name: "Other", status: "running" }),
  ];

  const items = buildChatStreamItems(messages, { subagents, isSubagentView: true });
  assert.deepEqual(
    items.map((it) => it.type),
    ["tool_group"]
  );
  assert.equal(items.some((it) => it.type === "subagent_group"), false);
  assert.equal(items.some((it) => it.type === "subagents_fallback"), false);
});

test("10. swarm only suppresses launch step and hides tool block when action is add", () => {
  const swarmList = makeMsg({
    id: "m-swarm-list",
    role: "tool",
    toolName: "swarm",
    toolArgs: '{"action":"list"}',
    content: "Tool: swarm",
    stepIndex: 10,
    spawnedSubagents: [{ id: "sub-list", name: "Worker", role: "coder" }],
  });
  const swarmListProse = makeMsg({
    id: "m-swarm-list-prose",
    role: "assistant",
    toolName: "swarm",
    toolArgs: '{"action":"list"}',
    content: "Checking swarm status",
    stepIndex: 11,
    spawnedSubagents: [{ id: "sub-list", name: "Worker", role: "coder" }],
  });
  const swarmEmptyArgs = makeMsg({
    id: "m-swarm-empty",
    role: "tool",
    toolName: "swarm",
    toolArgs: "",
    content: "Tool: swarm",
    stepIndex: 12,
    spawnedSubagents: [{ id: "sub-empty", name: "Worker", role: "coder" }],
  });
  const swarmAdd = makeMsg({
    id: "m-swarm-add",
    role: "tool",
    toolName: "SWARM",
    toolArgs: '{"action":"add"}',
    content: "Tool: SWARM",
    stepIndex: 13,
    spawnedSubagents: [{ id: "sub-add", name: "Adder", role: "coder" }],
  });
  const swarmAddUpper = makeMsg({
    id: "m-swarm-add-upper",
    role: "tool",
    toolName: "swarm",
    toolArgs: '{"action":" ADD "}',
    content: "Tool: swarm",
    stepIndex: 14,
    spawnedSubagents: [{ id: "sub-add-2", name: "Adder 2", role: "coder" }],
  });

  assert.equal(isSubagentLaunchOnlyMessage(swarmList), false);
  assert.equal(shouldHideRedundantSubagentToolBlock(swarmList), false);
  assert.equal(shouldHideRedundantSubagentToolBlock(swarmListProse), false);
  assert.equal(isSubagentLaunchOnlyMessage(swarmEmptyArgs), false);
  assert.equal(shouldHideRedundantSubagentToolBlock(swarmEmptyArgs), false);

  const listItems = buildChatStreamItems([swarmList], { subagents: [] });
  assert.deepEqual(
    listItems.map((it) => it.type),
    ["tool_group", "subagent_group"]
  );
  assert.equal(listItems[0].steps[0].id, "m-swarm-list");
  assert.equal(listItems[1].items[0].id, "sub-list");

  assert.equal(isSubagentLaunchOnlyMessage(swarmAdd), true);
  assert.equal(shouldHideRedundantSubagentToolBlock(swarmAdd), true);
  assert.equal(isSubagentLaunchOnlyMessage(swarmAddUpper), true);
  assert.equal(shouldHideRedundantSubagentToolBlock(swarmAddUpper), true);

  const addItems = buildChatStreamItems([swarmAdd], { subagents: [] });
  assert.deepEqual(
    addItems.map((it) => it.type),
    ["subagent_group"]
  );
  assert.equal(addItems[0].items[0].id, "sub-add");
});
