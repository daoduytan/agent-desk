import test from "node:test";
import assert from "node:assert/strict";
import {
  DEFAULT_NOTIFICATION_HASH,
  MAX_NOTIFICATION_RECORDS,
  RECENTLY_FINISHED_WINDOW_MS,
  applyNotificationPreferencesPatch,
  createNotificationCenterState,
  defaultNotificationPreferences,
  filterNotifications,
  formatNotificationBadge,
  isNotificationCategoryAllowed,
  isNotificationKindAllowed,
  isRecentlyFinishedSession,
  isVoiceToastAllowed,
  matchesNotificationFilters,
  normalizeNotificationRecords,
  notificationCategoryForKind,
  notificationCenterReducer,
  notificationRecordToHash,
  notificationTargetToHash,
  stripMarkdownPreview,
  toastDurationMs,
  toastFromVoiceEvent,
  upsertNotificationRecord,
} from "../src/lib/notifications.ts";
import type {
  NotificationKind,
  NotificationPreferences,
  NotificationRecord,
  NotificationTarget,
  PendingPermissionInfo,
  Session,
} from "../src/types.ts";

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

function makeNotification(
  overrides: Partial<NotificationRecord> = {}
): NotificationRecord {
  const kind = overrides.kind ?? "session_done";
  return {
    id: "notif-1",
    category: notificationCategoryForKind(kind),
    kind,
    severity: "info",
    title: "Title",
    body: "Body",
    projectName: "AgentDesk",
    createdAtMs: 1000,
    ...overrides,
  };
}

function makePrefs(
  overrides: Partial<NotificationPreferences> = {}
): NotificationPreferences {
  return { ...defaultNotificationPreferences(), ...overrides };
}

test("formatNotificationBadge hides zero and caps at 99+", () => {
  assert.equal(formatNotificationBadge(0), null);
  assert.equal(formatNotificationBadge(-5), null);
  assert.equal(formatNotificationBadge(Number.NaN), null);
  assert.equal(formatNotificationBadge(1), "1");
  assert.equal(formatNotificationBadge(42), "42");
  assert.equal(formatNotificationBadge(99), "99");
  assert.equal(formatNotificationBadge(100), "99+");
  assert.equal(formatNotificationBadge(999), "99+");
  assert.equal(formatNotificationBadge(Number.POSITIVE_INFINITY), "99+");
});

test("notificationTargetToHash maps all five target variants with encoding and fallbacks", () => {
  assert.equal(notificationTargetToHash(null), DEFAULT_NOTIFICATION_HASH);
  assert.equal(notificationTargetToHash(undefined), DEFAULT_NOTIFICATION_HASH);
  assert.equal(DEFAULT_NOTIFICATION_HASH, "/#/");

  assert.equal(
    notificationTargetToHash({
      type: "session",
      sessionId: "sess 1/a",
    }),
    "/#/session/sess%201%2Fa"
  );
  assert.equal(
    notificationTargetToHash({
      type: "session",
      sessionId: "root-1",
      subagentId: "sub/2",
    }),
    "/#/session/root-1/subagent/sub%2F2"
  );
  assert.equal(
    notificationTargetToHash({
      type: "session",
      sessionId: "   ",
      subagentId: "sub-1",
    }),
    "/#/"
  );
  assert.equal(
    notificationTargetToHash({
      type: "session",
      sessionId: "s 1!()*'",
    }),
    "/#/session/s%201%21%28%29%2A%27"
  );

  assert.equal(
    notificationTargetToHash({
      type: "pull_request",
      repoId: "org/repo",
      number: 42,
    }),
    "/#/prs/org%2Frepo/42"
  );
  assert.equal(
    notificationTargetToHash({
      type: "pull_request",
      repoId: "repo-1",
      number: 0,
    }),
    "/#/prs"
  );
  assert.equal(
    notificationTargetToHash({
      type: "pull_request",
      repoId: " ",
      number: 7,
    }),
    "/#/prs"
  );

  // WorkflowRun precedence: featureId > sessionId > runId > fallback.
  assert.equal(
    notificationTargetToHash({
      type: "workflow_run",
      runId: "wfr-1",
      featureId: "feat/1 2",
      sessionId: "sess-1",
    }),
    "/#/features?feature=feat%2F1%202"
  );
  assert.equal(
    notificationTargetToHash({
      type: "workflow_run",
      runId: "wfr-1",
      featureId: "  ",
      sessionId: "sess-1",
    }),
    "/#/session/sess-1"
  );
  assert.equal(
    notificationTargetToHash({
      type: "workflow_run",
      runId: "wfr/1",
    }),
    "/#/workflows?tab=runs&run=wfr%2F1"
  );
  assert.equal(
    notificationTargetToHash({
      type: "workflow_run",
      runId: " ",
    }),
    "/#/workflows?tab=runs"
  );

  // AutomationJob precedence: sessionId > jobId > fallback (never emits &run=).
  assert.equal(
    notificationTargetToHash({
      type: "automation_job",
      jobId: "job-1",
      runId: "arun-9",
      sessionId: "sess-auto",
    }),
    "/#/session/sess-auto"
  );
  const autoJobHash = notificationTargetToHash({
    type: "automation_job",
    jobId: "job việt/1",
    runId: "arun-9",
  });
  assert.equal(
    autoJobHash,
    "/#/workflows?tab=schedules&job=job%20vi%E1%BB%87t%2F1"
  );
  assert.equal(autoJobHash.includes("run="), false);
  assert.equal(
    notificationTargetToHash({
      type: "automation_job",
      jobId: "",
      runId: "arun-9",
    }),
    "/#/workflows?tab=schedules"
  );

  assert.equal(
    notificationTargetToHash({
      type: "app_update",
      version: "0.7.0-beta.1+mac",
    }),
    "/#/settings?tab=updates&version=0.7.0-beta.1%2Bmac"
  );
  assert.equal(
    notificationTargetToHash({
      type: "app_update",
      version: "  ",
    }),
    "/#/settings?tab=updates"
  );

  // Exhaustive type check: every NotificationTarget variant is covered.
  const allTargets: NotificationTarget[] = [
    { type: "session", sessionId: "s" },
    { type: "pull_request", repoId: "r", number: 1 },
    { type: "workflow_run", runId: "w" },
    { type: "automation_job", jobId: "a" },
    { type: "app_update", version: "1.0.0" },
  ];
  for (const target of allTargets) {
    const hash = notificationTargetToHash(target);
    assert.ok(hash.startsWith("/#/"), `unexpected hash for ${target.type}`);
  }
});

test("notificationRecordToHash uses target and falls back to default hash", () => {
  assert.equal(
    notificationRecordToHash(
      makeNotification({ target: { type: "session", sessionId: "s-9" } })
    ),
    "/#/session/s-9"
  );
  assert.equal(notificationRecordToHash(makeNotification()), "/#/");
});

test("isVoiceToastAllowed honors master and per-kind Tier-1 preferences", () => {
  const defaults = defaultNotificationPreferences();
  for (const kind of ["completed", "error", "permission"] as const) {
    assert.equal(isVoiceToastAllowed(kind, defaults), true);
    assert.equal(isVoiceToastAllowed(kind, undefined), true);
    assert.equal(isVoiceToastAllowed(kind, null), true);
  }

  assert.equal(isVoiceToastAllowed("completed", makePrefs({ enabled: false })), false);
  assert.equal(isVoiceToastAllowed("error", makePrefs({ enabled: false })), false);
  assert.equal(isVoiceToastAllowed("permission", makePrefs({ enabled: false })), false);

  assert.equal(
    isVoiceToastAllowed("completed", makePrefs({ sessionDone: false })),
    false
  );
  assert.equal(
    isVoiceToastAllowed("error", makePrefs({ sessionDone: false })),
    true
  );
  assert.equal(
    isVoiceToastAllowed("permission", makePrefs({ sessionError: false })),
    true
  );
  assert.equal(
    isVoiceToastAllowed("permission", makePrefs({ sessionPermission: false })),
    false
  );
  assert.equal(
    isVoiceToastAllowed("error", makePrefs({ sessionError: false })),
    false
  );

  // ToastKind aliases and direct NotificationKind calls.
  assert.equal(
    isVoiceToastAllowed("done", makePrefs({ sessionDone: false })),
    false
  );
  assert.equal(
    isVoiceToastAllowed("warn", makePrefs({ sessionPermission: false })),
    false
  );
  assert.equal(
    isVoiceToastAllowed("session_done", makePrefs({ sessionDone: false })),
    false
  );
  assert.equal(isVoiceToastAllowed("git_new_pr", makePrefs({ gitNewPr: false })), false);
  assert.equal(
    isVoiceToastAllowed("app_update", makePrefs({ appUpdate: false })),
    false
  );
});

test("default preferences, patch merge, and kind/category gating mirror Rust defaults", () => {
  const defaults = defaultNotificationPreferences();
  for (const kind of [
    "session_done",
    "session_error",
    "session_permission",
    "git_new_pr",
    "workflow_checkpoint",
    "workflow_status",
    "automation_status",
    "app_update",
  ] as NotificationKind[]) {
    assert.equal(isNotificationKindAllowed(kind, defaults), true);
    assert.equal(defaults.enabled, true);
  }
  for (const category of ["session", "git", "workflow", "update"] as const) {
    assert.equal(isNotificationCategoryAllowed(category, defaults), true);
  }

  const patched = applyNotificationPreferencesPatch(defaults, {
    gitNewPr: false,
    appUpdate: false,
    sessionDone: undefined,
  });
  assert.equal(patched.gitNewPr, false);
  assert.equal(patched.appUpdate, false);
  assert.equal(patched.sessionDone, true);
  assert.equal(patched.enabled, true);
  // Original remains unchanged (pure).
  assert.equal(defaults.gitNewPr, true);
  assert.equal(defaults.appUpdate, true);

  const unchanged = applyNotificationPreferencesPatch(patched, null);
  assert.deepEqual(unchanged, patched);
  assert.notEqual(unchanged, patched);

  assert.equal(isNotificationKindAllowed("git_new_pr", patched), false);
  assert.equal(isNotificationCategoryAllowed("git", patched), false);
  assert.equal(isNotificationCategoryAllowed("session", patched), true);
  assert.equal(
    isNotificationKindAllowed("git_new_pr", makePrefs({ enabled: false })),
    false
  );
  assert.equal(
    isNotificationCategoryAllowed("session", makePrefs({ enabled: false })),
    false
  );

  // Partial category enablement still allows category when one kind is on.
  const partial = makePrefs({
    workflowCheckpoint: false,
    workflowStatus: true,
    automationStatus: false,
  });
  assert.equal(isNotificationCategoryAllowed("workflow", partial), true);
  assert.equal(isNotificationKindAllowed("workflow_checkpoint", partial), false);
  assert.equal(isNotificationKindAllowed("workflow_status", partial), true);
  assert.equal(isNotificationKindAllowed("automation_status", partial), false);
});

test("normalizeNotificationRecords dedupes keeping first and caps at 200", () => {
  const raw: NotificationRecord[] = [
    makeNotification({ id: "dup", kind: "session_done" }),
    makeNotification({ id: "dup", kind: "session_error" }),
  ];
  for (let i = 0; i < 205; i++) {
    raw.push(makeNotification({ id: `item-${i}`, kind: "git_new_pr" }));
  }
  const normalized = normalizeNotificationRecords(raw);
  assert.equal(normalized.length, MAX_NOTIFICATION_RECORDS);
  assert.equal(normalized.length, 200);
  assert.equal(normalized[0].id, "dup");
  assert.equal(normalized[0].kind, "session_done");
  assert.equal(normalized[1].id, "item-0");
  assert.equal(normalized[MAX_NOTIFICATION_RECORDS - 1].id, "item-198");

  assert.deepEqual(normalizeNotificationRecords(raw, 0), []);
  assert.equal(normalizeNotificationRecords(raw, 3).length, 3);
});

test("upsertNotificationRecord prepends, replaces, dedupes, and caps at 200", () => {
  const initial = Array.from({ length: MAX_NOTIFICATION_RECORDS }, (_, i) =>
    makeNotification({ id: `r-${i}`, kind: "workflow_status", createdAtMs: 1000 - i })
  );

  const created = upsertNotificationRecord(
    initial,
    makeNotification({ id: "r-new", kind: "app_update", createdAtMs: 2000 })
  );
  assert.equal(created.length, 200);
  assert.equal(created[0].id, "r-new");
  assert.equal(created[199].id, "r-198");

  // Replacing an existing ID moves it to the front without growing the list.
  const replaced = upsertNotificationRecord(
    created,
    makeNotification({ id: "r-50", kind: "session_error", createdAtMs: 3000 })
  );
  assert.equal(replaced.length, 200);
  assert.equal(replaced[0].id, "r-50");
  assert.equal(replaced[0].kind, "session_error");
  assert.equal(replaced.filter((r) => r.id === "r-50").length, 1);

  // Input duplicates are deduped.
  const deduped = upsertNotificationRecord(
    [
      makeNotification({ id: "a", kind: "session_done" }),
      makeNotification({ id: "a", kind: "session_error" }),
    ],
    makeNotification({ id: "b", kind: "git_new_pr" })
  );
  assert.deepEqual(
    deduped.map((r) => r.id),
    ["b", "a"]
  );
});

test("filterNotifications covers all read status and category combinations", () => {
  const items = [
    makeNotification({ id: "s-unread", kind: "session_done", createdAtMs: 80 }),
    makeNotification({
      id: "s-read",
      kind: "session_error",
      createdAtMs: 70,
      readAtMs: 75,
    }),
    makeNotification({ id: "g-unread", kind: "git_new_pr", createdAtMs: 60 }),
    makeNotification({
      id: "g-read",
      kind: "git_new_pr",
      createdAtMs: 50,
      readAtMs: 55,
    }),
    makeNotification({
      id: "w-unread",
      kind: "workflow_checkpoint",
      createdAtMs: 40,
    }),
    makeNotification({
      id: "w-read",
      kind: "automation_status",
      createdAtMs: 30,
      readAtMs: 35,
    }),
    makeNotification({ id: "u-unread", kind: "app_update", createdAtMs: 20 }),
    makeNotification({
      id: "u-read",
      kind: "app_update",
      createdAtMs: 10,
      readAtMs: 15,
    }),
  ];

  const cases: Array<
    [
      "all" | "unread",
      "all" | "session" | "git" | "workflow" | "update",
      string[]
    ]
  > = [
    [
      "all",
      "all",
      [
        "s-unread",
        "s-read",
        "g-unread",
        "g-read",
        "w-unread",
        "w-read",
        "u-unread",
        "u-read",
      ],
    ],
    ["all", "session", ["s-unread", "s-read"]],
    ["all", "git", ["g-unread", "g-read"]],
    ["all", "workflow", ["w-unread", "w-read"]],
    ["all", "update", ["u-unread", "u-read"]],
    ["unread", "all", ["s-unread", "g-unread", "w-unread", "u-unread"]],
    ["unread", "session", ["s-unread"]],
    ["unread", "git", ["g-unread"]],
    ["unread", "workflow", ["w-unread"]],
    ["unread", "update", ["u-unread"]],
  ];

  for (const [read, category, expected] of cases) {
    const positional = filterNotifications(items, read, category);
    assert.deepEqual(
      positional.map((r) => r.id),
      expected,
      `positional mismatch for (${read}, ${category})`
    );
    const viaOptions = filterNotifications(items, { read, category });
    assert.deepEqual(
      viaOptions.map((r) => r.id),
      expected,
      `options mismatch for (${read}, ${category})`
    );
  }

  assert.deepEqual(
    filterNotifications(items, { kind: "git_new_pr" }).map((r) => r.id),
    ["g-unread", "g-read"]
  );
  assert.equal(
    matchesNotificationFilters(items[1], { read: "unread" }),
    false
  );
  assert.equal(
    matchesNotificationFilters(items[0], { read: "unread", category: "session" }),
    true
  );
});

test("reducer snapshot, live creation, unread tracking, and pruning at 200", () => {
  let state = createNotificationCenterState();
  assert.deepEqual(state.items, []);
  assert.equal(state.unreadCount, 0);
  assert.equal(state.readFilter, "all");
  assert.equal(state.categoryFilter, "all");
  assert.deepEqual(state.preferences, defaultNotificationPreferences());

  const raw = [
    makeNotification({ id: "dup", kind: "session_done", createdAtMs: 5000 }),
    makeNotification({ id: "dup", kind: "session_error", createdAtMs: 4000 }),
    ...Array.from({ length: 205 }, (_, i) =>
      makeNotification({ id: `item-${i}`, kind: "git_new_pr", createdAtMs: 3000 - i })
    ),
  ];
  state = notificationCenterReducer(state, {
    type: "snapshot",
    notifications: raw,
    unreadCount: 123,
  });
  assert.equal(state.items.length, 200);
  assert.equal(state.items[0].id, "dup");
  assert.equal(state.items[0].kind, "session_done");
  assert.equal(state.unreadCount, 123);

  state = notificationCenterReducer(
    { ...state, items: [] },
    { type: "snapshot", notifications: [], unreadCount: 0 }
  );
  // Unread 0 -> 1
  state = notificationCenterReducer(state, {
    type: "notificationCreated",
    notification: makeNotification({ id: "n-1", kind: "session_done" }),
  });
  assert.equal(state.items.length, 1);
  assert.equal(state.unreadCount, 1);

  // Replacing unread with unread does not double-count.
  state = notificationCenterReducer(state, {
    type: "notificationCreated",
    notification: makeNotification({ id: "n-1", kind: "session_error" }),
  });
  assert.equal(state.items.length, 1);
  assert.equal(state.items[0].kind, "session_error");
  assert.equal(state.unreadCount, 1);

  // Replacing unread with read decrements; then read->unread increments and moves to front.
  state = notificationCenterReducer(state, {
    type: "notificationCreated",
    notification: makeNotification({
      id: "n-1",
      kind: "session_error",
      readAtMs: 150,
    }),
  });
  assert.equal(state.unreadCount, 0);
  state = notificationCenterReducer(state, {
    type: "notificationCreated",
    notification: makeNotification({ id: "n-2", kind: "git_new_pr" }),
  });
  state = notificationCenterReducer(state, {
    type: "notificationCreated",
    notification: makeNotification({ id: "n-1", kind: "session_error" }),
  });
  assert.deepEqual(state.items.map((r) => r.id), ["n-1", "n-2"]);
  assert.equal(state.unreadCount, 2);

  // Authoritative unreadCount overrides local delta.
  state = notificationCenterReducer(state, {
    type: "notificationCreated",
    notification: makeNotification({ id: "n-3", kind: "app_update" }),
    unreadCount: 77,
  });
  assert.equal(state.items[0].id, "n-3");
  assert.equal(state.unreadCount, 77);

  // Pruning a read tail increments unread by 1 (inserted unread, pruned read).
  const seedReadTail = Array.from(
    { length: MAX_NOTIFICATION_RECORDS },
    (_, i) =>
      makeNotification({
        id: `t-${i}`,
        kind: "workflow_status",
        createdAtMs: 1000 - i,
        readAtMs: i === MAX_NOTIFICATION_RECORDS - 1 ? 50 : undefined,
      })
  );
  let pruned = createNotificationCenterState({
    items: seedReadTail,
    unreadCount: 199,
  });
  // Note: createNotificationCenterState normalizes items but doesn't change unreadCount.
  pruned = notificationCenterReducer(pruned, {
    type: "notificationCreated",
    notification: makeNotification({ id: "t-new", kind: "app_update" }),
  });
  assert.equal(pruned.items.length, 200);
  assert.equal(pruned.items[0].id, "t-new");
  assert.equal(pruned.items[199].id, "t-198");
  assert.equal(pruned.unreadCount, 200);

  // Pruning an unread tail nets zero.
  pruned = notificationCenterReducer(pruned, {
    type: "notificationCreated",
    notification: makeNotification({ id: "t-new-2", kind: "git_new_pr" }),
  });
  assert.equal(pruned.items.length, 200);
  assert.equal(pruned.items[0].id, "t-new-2");
  assert.equal(pruned.items[199].id, "t-197");
  assert.equal(pruned.unreadCount, 200);
});

test("reducer read/delete/clear/preferences/filter operations", () => {
  let state = createNotificationCenterState({
    items: [
      makeNotification({ id: "a", kind: "session_done", createdAtMs: 30 }),
      makeNotification({
        id: "b",
        kind: "git_new_pr",
        createdAtMs: 20,
        readAtMs: 25,
      }),
      makeNotification({ id: "c", kind: "app_update", createdAtMs: 10 }),
    ],
    unreadCount: 2,
  });

  state = notificationCenterReducer(state, {
    type: "notificationsChanged",
    unreadCount: 5,
  });
  assert.equal(state.unreadCount, 5);

  // Already-read item preserves timestamp and count.
  state = notificationCenterReducer(state, {
    type: "notificationMarkedRead",
    id: "b",
    readAtMs: 100,
  });
  assert.equal(state.items.find((r) => r.id === "b")?.readAtMs, 25);
  assert.equal(state.unreadCount, 5);

  // Unread -> read sets timestamp and decrements.
  state = notificationCenterReducer(state, {
    type: "notificationMarkedRead",
    id: " a ",
    readAtMs: 100,
  });
  assert.equal(state.items.find((r) => r.id === "a")?.readAtMs, 100);
  assert.equal(state.unreadCount, 4);

  // Authoritative unread count applies even for off-list IDs.
  state = notificationCenterReducer(state, {
    type: "notificationMarkedRead",
    id: "off-page",
    readAtMs: 105,
    unreadCount: 3,
  });
  assert.equal(state.unreadCount, 3);

  // Mark all read preserves existing timestamps and fills unread ones.
  state = notificationCenterReducer(state, {
    type: "allNotificationsMarkedRead",
    readAtMs: 200,
  });
  assert.equal(state.items.find((r) => r.id === "a")?.readAtMs, 100);
  assert.equal(state.items.find((r) => r.id === "b")?.readAtMs, 25);
  assert.equal(state.items.find((r) => r.id === "c")?.readAtMs, 200);
  assert.equal(state.unreadCount, 0);

  // Delete read record keeps count; delete unread decrements; authoritative overrides.
  state = notificationCenterReducer(state, {
    type: "notificationCreated",
    notification: makeNotification({ id: "u1", kind: "session_done" }),
  });
  state = notificationCenterReducer(state, {
    type: "notificationCreated",
    notification: makeNotification({ id: "u2", kind: "app_update" }),
  });
  assert.equal(state.unreadCount, 2);

  state = notificationCenterReducer(state, {
    type: "notificationDeleted",
    id: "b",
  });
  assert.equal(state.items.some((r) => r.id === "b"), false);
  assert.equal(state.unreadCount, 2);

  state = notificationCenterReducer(state, {
    type: "notificationDeleted",
    id: "u1",
  });
  assert.equal(state.unreadCount, 1);

  state = notificationCenterReducer(state, {
    type: "notificationDeleted",
    id: "u2",
    unreadCount: 9,
  });
  assert.equal(state.unreadCount, 9);

  // Missing/blank delete is a no-op.
  state = notificationCenterReducer(state, {
    type: "notificationDeleted",
    id: "   ",
  });
  assert.equal(state.unreadCount, 9);

  state = notificationCenterReducer(state, { type: "notificationsCleared" });
  assert.deepEqual(state.items, []);
  assert.equal(state.unreadCount, 0);

  const prefs = makePrefs({ enabled: false, gitNewPr: false });
  state = notificationCenterReducer(state, {
    type: "notificationPreferencesUpdated",
    preferences: prefs,
  });
  assert.deepEqual(state.preferences, prefs);

  state = notificationCenterReducer(state, {
    type: "readFilterChanged",
    filter: "unread",
  });
  state = notificationCenterReducer(state, {
    type: "categoryFilterChanged",
    filter: "git",
  });
  assert.equal(state.readFilter, "unread");
  assert.equal(state.categoryFilter, "git");
});
