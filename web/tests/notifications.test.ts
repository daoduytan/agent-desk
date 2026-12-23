import test from "node:test";
import assert from "node:assert/strict";
import {
  RECENTLY_FINISHED_WINDOW_MS,
  isRecentlyFinishedSession,
  stripMarkdownPreview,
  toastDurationMs,
  toastFromVoiceEvent,
} from "../src/lib/notifications.ts";
import type { PendingPermissionInfo, Session } from "../src/types.ts";

function makeSession(overrides: Partial<Session> = {}): Session {
  return {
    id: "s-1",
    nodeId: "local",
    agentType: "antigravity",
    workspacePath: "/Users/dev/demo",
    projectName: "DemoApp",
    title: "Implement push toast",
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

test("stripMarkdownPreview removes markdown syntax and collapses whitespace", () => {
  const raw =
    "## Summary\n- Fixed **Web Push** in [`runtime.rs`](file:///runtime.rs)\n```ts\nconst x = 1;\n```\nDone!";
  const cleaned = stripMarkdownPreview(raw, 120);
  assert.equal(cleaned.includes("##"), false);
  assert.equal(cleaned.includes("**"), false);
  assert.equal(cleaned.includes("```"), false);
  assert.match(cleaned, /Summary/);
  assert.match(cleaned, /Fixed Web Push/);
  assert.match(cleaned, /Done!/);

  const longText = "a".repeat(200);
  const truncated = stripMarkdownPreview(longText, 50);
  assert.ok(truncated.length <= 50);
  assert.ok(truncated.endsWith("…"));
});

test("toastFromVoiceEvent builds done, error, and permission notices with fallbacks", () => {
  const sess = makeSession({
    id: "s-done",
    projectName: "AgentDesk",
    title: "Fix PWA notifications",
    summary: "**Completed** all unit tests.",
  });

  const doneToast = toastFromVoiceEvent(
    {
      kind: "completed",
      sessionId: "s-done",
      projectName: "AgentDesk",
      summary: "**Completed** all unit tests.",
      dedupeKey: "rt-completed:s-done:1",
    },
    [sess],
    []
  );
  assert.equal(doneToast.kind, "done");
  assert.equal(doneToast.sessionId, "s-done");
  assert.equal(doneToast.projectName, "AgentDesk");
  assert.equal(doneToast.title, "Fix PWA notifications");
  assert.equal(doneToast.message, "Completed all unit tests.");

  const errToast = toastFromVoiceEvent(
    {
      kind: "error",
      sessionId: "s-done",
      projectName: "AgentDesk",
      summary: "cargo test failed",
      dedupeKey: "error:s-done:1",
    },
    [sess],
    []
  );
  assert.equal(errToast.kind, "error");
  assert.equal(errToast.message, "cargo test failed");

  const perm: PendingPermissionInfo = {
    id: "perm-1",
    sessionId: "sub-9",
    parentSessionId: "s-done",
    subagentName: "Auditor",
    toolName: "run_command",
    summary: "git push origin main",
    argsJson: "{}",
    createdAt: 2000,
    questions: [],
  };
  const permToast = toastFromVoiceEvent(
    {
      kind: "permission",
      sessionId: "s-done",
      subagentId: "sub-9",
      permissionId: "perm-1",
      stepIndex: 0,
      projectName: "AgentDesk",
      dedupeKey: "permission:perm-1:0",
    },
    [sess],
    [perm]
  );
  assert.equal(permToast.kind, "warn");
  assert.equal(permToast.sessionId, "s-done");
  assert.equal(permToast.subagentId, "sub-9");
  assert.equal(permToast.title, "Fix PWA notifications · Auditor");
  assert.equal(permToast.message, "git push origin main");
});

test("toastDurationMs returns longer duration for warn and error than done", () => {
  assert.equal(toastDurationMs("done"), 6000);
  assert.equal(toastDurationMs("warn"), 7500);
  assert.equal(toastDurationMs("error"), 7500);
});

test("isRecentlyFinishedSession checks unread set and 30m completion window", () => {
  const now = 10_000_000;
  const recent = makeSession({
    id: "s-recent",
    status: "idle",
    lastCompletedAt: now - 5 * 60 * 1000,
  });
  const stale = makeSession({
    id: "s-stale",
    status: "idle",
    lastCompletedAt: now - RECENTLY_FINISHED_WINDOW_MS - 1000,
  });
  const running = makeSession({
    id: "s-running",
    status: "running",
    lastCompletedAt: now - 1000,
  });

  assert.equal(isRecentlyFinishedSession(recent, now), true);
  assert.equal(isRecentlyFinishedSession(stale, now), false);
  assert.equal(
    isRecentlyFinishedSession(stale, now, new Set(["s-stale"])),
    true
  );
  assert.equal(isRecentlyFinishedSession(running, now), false);
});
