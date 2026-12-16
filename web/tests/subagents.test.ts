import test from "node:test";
import assert from "node:assert/strict";
import {
  effectivePermissionSessionId,
  hasActiveSubagent,
  isSubagentActive,
  permissionBelongsToSession,
  type ChatMessage,
  type PendingPermissionInfo,
  type Session,
  type SubagentInfo,
} from "../src/types.ts";
import { mergeMessages, mergeTailMessages } from "../src/lib/format.ts";
import {
  computeLastMessageSignature,
  effectiveSubagentStatus,
  formatActiveSubagentsSummary,
  hashForSession,
  hashForSubagent,
  parseRouteFromHash,
  permissionSubagentBadgeLabel,
  permissionViewSubagentTarget,
  reconcileSessionsOnPermissionResolved,
  shouldAutoScrollSubagentDetail,
  shouldPollForSubagents,
  subagentDisplayName,
  subagentStatusLabel,
} from "../src/lib/subagents.ts";

function makeSession(overrides: Partial<Session> = {}): Session {
  return {
    id: "root-1",
    nodeId: "local",
    agentType: "antigravity",
    workspacePath: "/tmp/ws",
    projectName: "ws",
    title: "Root Session",
    status: "idle",
    summary: "",
    activity: "",
    parentSessionId: "",
    labelIds: [],
    groupId: "",
    pinnedAt: null,
    lifecycleState: "active",
    model: "",
    isMultiAgent: false,
    lastCompletedAt: null,
    updatedAt: 1000,
    ...overrides,
  };
}

function makeSubagent(overrides: Partial<SubagentInfo> = {}): SubagentInfo {
  return {
    id: "sub-1",
    parentId: "root-1",
    name: "Researcher",
    role: "research",
    status: "idle",
    summary: "",
    activity: "",
    updatedAt: 1000,
    ...overrides,
  };
}

function makePerm(
  overrides: Partial<PendingPermissionInfo> = {}
): PendingPermissionInfo {
  return {
    id: "perm-1",
    sessionId: "root-1",
    toolName: "run_command",
    summary: "cargo test",
    argsJson: "{}",
    createdAt: 1000,
    ...overrides,
  };
}

function makeMsg(stepIndex: number, content = `msg-${stepIndex}`): ChatMessage {
  return {
    id: `m-${stepIndex}`,
    sessionId: "sub-1",
    stepIndex,
    role: "assistant",
    content,
    attachments: [],
    thinking: "",
    toolName: "",
    toolArgs: "",
    agentType: "antigravity",
    model: "",
    isBranchContext: false,
    createdAt: 1000 + stepIndex,
  };
}

test("parseRouteFromHash parses session and subagent deep links safely", () => {
  assert.deepEqual(parseRouteFromHash(""), { sessionId: null, subagentId: null });
  assert.deepEqual(parseRouteFromHash("#/"), { sessionId: null, subagentId: null });
  assert.deepEqual(parseRouteFromHash("#/session/parent-1"), {
    sessionId: "parent-1",
    subagentId: null,
  });
  assert.deepEqual(parseRouteFromHash("#/session/parent-1/subagent/sub-9"), {
    sessionId: "parent-1",
    subagentId: "sub-9",
  });
  assert.deepEqual(
    parseRouteFromHash(
      hashForSubagent("parent 1/a", "sub:2/b")
    ),
    {
      sessionId: "parent 1/a",
      subagentId: "sub:2/b",
    }
  );
  assert.equal(hashForSession("s/1"), "#/session/s%2F1");
  assert.deepEqual(parseRouteFromHash("#/session/p1/subagent/"), {
    sessionId: "p1",
    subagentId: null,
  });
});

test("permission attribution routes subagent permissions to parent session", () => {
  const direct = makePerm({ sessionId: "root-1" });
  assert.equal(effectivePermissionSessionId(direct), "root-1");
  assert.equal(permissionBelongsToSession(direct, "root-1"), true);
  assert.equal(permissionBelongsToSession(direct, "sub-1"), false);
  assert.equal(permissionSubagentBadgeLabel(direct), null);
  assert.equal(permissionViewSubagentTarget(direct), null);

  const subPerm = makePerm({
    sessionId: "sub-1",
    parentSessionId: "root-1",
    subagentName: "Codebase Researcher",
  });
  assert.equal(effectivePermissionSessionId(subPerm), "root-1");
  assert.equal(permissionBelongsToSession(subPerm, "root-1"), true);
  assert.equal(permissionBelongsToSession(subPerm, "sub-1"), true);
  assert.equal(permissionBelongsToSession(subPerm, "other"), false);
  assert.equal(
    permissionSubagentBadgeLabel(subPerm),
    "Subagent: Codebase Researcher"
  );
  assert.deepEqual(permissionViewSubagentTarget(subPerm, null), {
    parentSessionId: "root-1",
    subagentId: "sub-1",
  });
  assert.equal(permissionViewSubagentTarget(subPerm, "sub-1"), null);

  const unnamedSubPerm = makePerm({
    sessionId: "abcdef1234567890",
    parentSessionId: "root-1",
  });
  assert.equal(
    permissionSubagentBadgeLabel(unnamedSubPerm),
    "Subagent: #abcdef12"
  );
});

test("subagent status, active predicates, and inbox summary formatting", () => {
  const idle = makeSubagent({ status: "idle" });
  const running = makeSubagent({ id: "sub-2", name: "Tester", status: "running" });
  const waiting = makeSubagent({
    id: "sub-3",
    name: "Reviewer",
    status: "idle",
    hasPendingPermission: true,
  });
  const fourth = makeSubagent({
    id: "đọc-mã-nguồn-1234",
    name: "",
    status: "running",
  });

  assert.equal(isSubagentActive(idle), false);
  assert.equal(isSubagentActive(running), true);
  assert.equal(isSubagentActive(waiting), true);
  assert.equal(effectiveSubagentStatus(waiting), "waiting_permission");
  assert.equal(subagentStatusLabel(waiting), "Cần duyệt");
  assert.equal(subagentDisplayName("đọc-mã-nguồn-1234", fourth), "Subagent #đọc-mã-n");

  const sessIdle = makeSession({ subagents: [idle] });
  assert.equal(hasActiveSubagent(sessIdle), false);
  assert.equal(formatActiveSubagentsSummary(sessIdle.subagents), null);

  const sessMany = makeSession({ subagents: [idle, running, waiting, fourth] });
  assert.equal(hasActiveSubagent(sessMany), true);
  assert.deepEqual(formatActiveSubagentsSummary(sessMany.subagents), {
    line: "Subagent: Tester, Reviewer (+1)",
    hasWaitingPermission: true,
  });
});

test("conditional polling only runs when visible, authenticated, and active or viewing", () => {
  const idleSession = makeSession({
    waitingSubagents: false,
    subagents: [makeSubagent({ status: "idle" })],
  });
  const waitingFlagSession = makeSession({ waitingSubagents: true });
  const runningSubSession = makeSession({
    subagents: [makeSubagent({ status: "running" })],
  });

  assert.equal(
    shouldPollForSubagents({
      authenticated: true,
      isVisible: true,
      activeSubagentId: null,
      sessions: [idleSession],
    }),
    false
  );
  assert.equal(
    shouldPollForSubagents({
      authenticated: true,
      isVisible: false,
      activeSubagentId: "sub-1",
      sessions: [runningSubSession],
    }),
    false
  );
  assert.equal(
    shouldPollForSubagents({
      authenticated: false,
      isVisible: true,
      activeSubagentId: "sub-1",
      sessions: [runningSubSession],
    }),
    false
  );
  assert.equal(
    shouldPollForSubagents({
      authenticated: true,
      isVisible: true,
      activeSubagentId: "sub-1",
      sessions: [idleSession],
    }),
    true
  );
  assert.equal(
    shouldPollForSubagents({
      authenticated: true,
      isVisible: true,
      activeSubagentId: null,
      sessions: [waitingFlagSession],
    }),
    true
  );
  assert.equal(
    shouldPollForSubagents({
      authenticated: true,
      isVisible: true,
      activeSubagentId: null,
      sessions: [runningSubSession],
    }),
    true
  );
});

test("mergeTailMessages preserves loaded older pages while updating latest tail", () => {
  const loadedWithOlder = [makeMsg(1), makeMsg(2), makeMsg(3, "old-3"), makeMsg(4, "old-4")];
  const freshTail = [makeMsg(3, "new-3"), makeMsg(4, "new-4"), makeMsg(5, "new-5")];
  const merged = mergeTailMessages(loadedWithOlder, false, null, freshTail, true, 3);

  assert.deepEqual(
    merged.messages.map((m) => [m.stepIndex, m.content]),
    [
      [1, "msg-1"],
      [2, "msg-2"],
      [3, "new-3"],
      [4, "new-4"],
      [5, "new-5"],
    ]
  );
  assert.equal(merged.hasMore, false);
  assert.equal(merged.nextBeforeStep, null);

  const olderMerged = mergeMessages([makeMsg(0)], [makeMsg(1), makeMsg(2)]);
  assert.deepEqual(
    olderMerged.map((m) => m.stepIndex),
    [0, 1, 2]
  );
});

test("reconcileSessionsOnPermissionResolved clears stale waiting_permission on subagent and parent", () => {
  const subPerm = makePerm({
    id: "acp-perm-sub-1",
    sessionId: "sub-1",
    parentSessionId: "root-1",
    subagentName: "Researcher",
  });
  const parent = makeSession({
    id: "root-1",
    status: "waiting_permission",
    waitingSubagents: true,
    subagents: [
      makeSubagent({
        id: "sub-1",
        parentId: "root-1",
        status: "waiting_permission",
        hasPendingPermission: true,
      }),
    ],
  });

  const out = reconcileSessionsOnPermissionResolved(
    [parent],
    [],
    {},
    "acp-perm-sub-1",
    "sub-1",
    subPerm,
    2000
  );
  assert.equal(out.isSubagentPermission, true);
  assert.equal(out.sessions[0].status, "idle");
  assert.equal(out.sessions[0].waitingSubagents, false);
  assert.equal(out.sessions[0].subagents?.[0].status, "idle");
  assert.equal(out.sessions[0].subagents?.[0].hasPendingPermission, false);

  // Also detects subagent permission via matching subagent entry even if resolvedPerm wasn't in cache.
  const parentStillRunningOther = makeSession({
    id: "root-2",
    status: "waiting_permission",
    waitingSubagents: true,
    subagents: [
      makeSubagent({
        id: "sub-2",
        parentId: "root-2",
        status: "waiting_permission",
        hasPendingPermission: true,
      }),
      makeSubagent({
        id: "sub-3",
        parentId: "root-2",
        status: "running",
      }),
    ],
  });
  const outFallback = reconcileSessionsOnPermissionResolved(
    [parentStillRunningOther],
    [],
    {},
    "acp-perm-sub-2",
    "sub-2",
    undefined,
    2500
  );
  assert.equal(outFallback.isSubagentPermission, true);
  assert.equal(outFallback.sessions[0].status, "running");
  assert.equal(outFallback.sessions[0].waitingSubagents, true);
  assert.equal(outFallback.sessions[0].subagents?.[0].status, "idle");
  assert.equal(outFallback.sessions[0].subagents?.[0].hasPendingPermission, false);
});

test("shouldAutoScrollSubagentDetail avoids sticky skip after prepending older messages", () => {
  const initial = [makeMsg(31), makeMsg(60)];
  const sigInitial = computeLastMessageSignature(initial);
  assert.equal(
    shouldAutoScrollSubagentDetail(
      { sig: "empty", permCount: 0 },
      { sig: sigInitial, permCount: 0 }
    ),
    true
  );

  // Prepending older messages keeps tail signature identical -> no scroll jump.
  const withOlder = mergeMessages([makeMsg(1), makeMsg(30)], initial);
  const sigWithOlder = computeLastMessageSignature(withOlder);
  assert.equal(sigWithOlder, sigInitial);
  assert.equal(
    shouldAutoScrollSubagentDetail(
      { sig: sigInitial, permCount: 0 },
      { sig: sigWithOlder, permCount: 0 }
    ),
    false
  );

  // Subsequent live tail message MUST still auto-scroll (never skipped by sticky flag).
  const withLiveTail = [...withOlder, makeMsg(61)];
  const sigLiveTail = computeLastMessageSignature(withLiveTail);
  assert.equal(
    shouldAutoScrollSubagentDetail(
      { sig: sigWithOlder, permCount: 0 },
      { sig: sigLiveTail, permCount: 0 }
    ),
    true
  );

  // New permission scrolls, resolving permission does not force-scroll.
  assert.equal(
    shouldAutoScrollSubagentDetail(
      { sig: sigLiveTail, permCount: 0 },
      { sig: sigLiveTail, permCount: 1 }
    ),
    true
  );
  assert.equal(
    shouldAutoScrollSubagentDetail(
      { sig: sigLiveTail, permCount: 1 },
      { sig: sigLiveTail, permCount: 0 }
    ),
    false
  );
});
