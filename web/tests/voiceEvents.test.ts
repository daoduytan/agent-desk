import test from "node:test";
import assert from "node:assert/strict";
import { createSeenKeyTracker, createVoiceEventTracker } from "../src/lib/voiceEvents.ts";
import type { PendingPermissionInfo, Session } from "../src/types.ts";

function makeSession(overrides: Partial<Session> = {}): Session {
  return {
    id: "s1",
    agentType: "antigravity",
    projectId: "p1",
    projectName: "agent-desk",
    workspacePath: "/tmp/ws",
    nodeId: "local",
    title: "Test",
    summary: "Tóm tắt cũ",
    status: "running",
    lifecycleState: "active",
    pinnedAt: null,
    labelIds: [],
    groupId: "",
    parentSessionId: "",
    updatedAt: 1000,
    isMultiAgent: false,
    ...overrides,
  };
}

function makePerm(id: string, sessionId = "s1"): PendingPermissionInfo {
  return {
    id,
    sessionId,
    toolName: "run_command",
    summary: "cargo test",
    argsJson: "{}",
    createdAt: 1000,
  };
}

test("seedFromSnapshot emits nothing on initial load", () => {
  const tracker = createVoiceEventTracker();
  tracker.seedFromSnapshot([makeSession({ status: "idle" })], [makePerm("perm1")]);
  const events = tracker.onSnapshotLoaded([makeSession({ status: "idle" })], [makePerm("perm1")]);
  assert.deepEqual(events, []);
});

test("cancelled turnCompleted suppresses immediate snapshot running->idle announcement", () => {
  const tracker = createVoiceEventTracker();
  tracker.seedFromSnapshot([makeSession({ status: "running", updatedAt: 1000 })], []);

  const rtEvents = tracker.onTurnCompleted({
    sessionId: "s1",
    cancelled: true,
    error: null,
    assistantText: "partial",
    session: makeSession({ status: "idle", updatedAt: 1001 }),
  });
  assert.deepEqual(rtEvents, []);

  // Backend returns server timestamp after reload — must NOT announce cancelled turn.
  const snapEvents = tracker.onSnapshotLoaded(
    [makeSession({ status: "idle", updatedAt: 2050 })],
    []
  );
  assert.deepEqual(snapEvents, []);
});

test("realtime turnCompleted emits once with captured assistantText and suppresses duplicate snapshot; onTurnStarted clears suppression", () => {
  const tracker = createVoiceEventTracker();
  tracker.seedFromSnapshot([makeSession({ status: "running", updatedAt: 1000 })], []);

  const rtEvents = tracker.onTurnCompleted({
    sessionId: "s1",
    cancelled: false,
    error: null,
    assistantText: "Đã xong toàn bộ.",
    session: makeSession({ status: "running", updatedAt: 1000 }),
  });
  assert.equal(rtEvents.length, 1);
  assert.equal(rtEvents[0].kind, "completed");
  assert.equal(rtEvents[0].assistantText, "Đã xong toàn bộ.");

  const dupSnap = tracker.onSnapshotLoaded(
    [makeSession({ status: "idle", updatedAt: 2050 })],
    []
  );
  assert.deepEqual(dupSnap, []);

  // Next turn clears suppression and announces cleanly.
  tracker.onTurnStarted("s1");
  const nextSnap = tracker.onSnapshotLoaded(
    [makeSession({ status: "running", updatedAt: 3000 })],
    []
  );
  assert.deepEqual(nextSnap, []);
  const externalComplete = tracker.onSnapshotLoaded(
    [makeSession({ status: "idle", updatedAt: 3500 })],
    []
  );
  assert.equal(externalComplete.length, 1);
  assert.equal(externalComplete[0].kind, "completed");
});

test("snapshot diff detects external subagent completion and new permissions without duplicating", () => {
  const tracker = createVoiceEventTracker();
  tracker.seedFromSnapshot(
    [
      makeSession({
        id: "parent",
        status: "running",
        subagents: [{ id: "sub1", name: "Researcher", role: "research", status: "running", updatedAt: 10 }],
      }),
    ],
    []
  );

  const events = tracker.onSnapshotLoaded(
    [
      makeSession({
        id: "parent",
        status: "idle",
        updatedAt: 2000,
        subagents: [{ id: "sub1", name: "Researcher", role: "research", status: "completed", updatedAt: 20 }],
      }),
    ],
    [makePerm("p-ext", "parent")]
  );
  assert.ok(events.some((e) => e.kind === "completed" && !e.subagentId));
  assert.ok(events.some((e) => e.kind === "completed" && e.subagentId === "sub1"));
  assert.ok(events.some((e) => e.kind === "permission" && e.permissionId === "p-ext"));

  const seen = createSeenKeyTracker(2);
  assert.equal(seen.mark("a"), true);
  assert.equal(seen.mark("a"), false);
  assert.equal(seen.mark("b"), true);
  assert.equal(seen.mark("c"), true);
  assert.equal(seen.mark("a"), true);
});

test("stale idle snapshot arriving right after onTurnStarted does not emit false completion", () => {
  const tracker = createVoiceEventTracker();
  tracker.seedFromSnapshot([makeSession({ id: "s1", status: "idle", updatedAt: 1000 })], []);

  // User sends a message -> WS delivers turn_started before an in-flight /api/state returns.
  tracker.onTurnStarted("s1");

  // Stale snapshot still says idle -> must NOT announce completion.
  const staleEvents = tracker.onSnapshotLoaded(
    [makeSession({ id: "s1", status: "idle", summary: "Prompt người dùng", updatedAt: 1000 })],
    []
  );
  assert.deepEqual(staleEvents, []);

  // Once a snapshot catches up to running, subsequent idle IS a real completion.
  const runningSnap = tracker.onSnapshotLoaded(
    [makeSession({ id: "s1", status: "running", updatedAt: 1100 })],
    []
  );
  assert.deepEqual(runningSnap, []);

  const doneSnap = tracker.onSnapshotLoaded(
    [makeSession({ id: "s1", status: "idle", summary: "Đã xong", updatedAt: 1500 })],
    []
  );
  assert.equal(doneSnap.length, 1);
  assert.equal(doneSnap[0].kind, "completed");
});
