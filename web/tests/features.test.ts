import test from "node:test";
import assert from "node:assert/strict";
import {
  ApiRequestError,
  addFeatureTask,
  cancelFeature,
  confirmFeature,
  createFeature,
  decideFeatureCheckpoint,
  deleteFeature,
  deleteFeatureTask,
  formatApiError,
  getFeature,
  listFeatures,
  pauseFeature,
  planFeature,
  reorderFeatureTasks,
  resumeFeature,
  runFeature,
  runFeatureTask,
  updateFeature,
  updateFeatureTask,
} from "../src/api.ts";
import {
  MAX_FEATURE_TITLE_CHARS,
  MAX_TASK_TITLE_CHARS,
  activeCheckpointReviewTaskId,
  activeFeatureBanners,
  canCancelFeature,
  canEditTaskStatusRow,
  canPauseFeature,
  canResumeFeature,
  canRunTaskRow,
  computeFallbackWaves,
  computeFeatureBadgeCounts,
  computeReorderedTaskIds,
  featureAdvanceModeLabel,
  featureStatusLabel,
  featureTaskStatusLabel,
  filterFeatures,
  hashForFeatures,
  isActiveFeatureStatus,
  isDefaultExecutionPolicy,
  normalizeExecutionPolicy,
  parseFeatureRouteFromHash,
  removeFeatureFromList,
  resolveFeatureWaves,
  upsertFeatureInList,
  validateNewFeatureDraft,
  validateTaskDraft,
} from "../src/lib/features.ts";
import type {
  FeatureAdvanceMode,
  FeatureStatus,
  FeatureTask,
  FeatureTaskStatus,
  FeatureView,
  StateResponse,
  UpdateTaskInput,
  WorkflowRunStatus,
} from "../src/types.ts";

function makeTask(
  id: string,
  overrides: Partial<FeatureTask> = {}
): FeatureTask {
  return {
    id,
    title: `Task ${id}`,
    status: "todo",
    order: 0,
    createdAt: 1_000,
    updatedAt: 1_000,
    ...overrides,
  };
}

function makeFeature(
  id: string,
  overrides: Partial<Omit<FeatureView, "progress">> & {
    status?: FeatureStatus;
    activeRunStatus?: WorkflowRunStatus | null;
    currentTaskId?: string | null;
    currentTaskTitle?: string | null;
    progress?: Partial<FeatureView["progress"]>;
  } = {}
): FeatureView {
  const tasks = overrides.tasks ?? [];
  const doneTasks = tasks.filter((t) => t.status === "done").length;
  const doingTasks = tasks.filter((t) => t.status === "doing").length;
  const reviewTasks = tasks.filter((t) => t.status === "review").length;
  const failedTasks = tasks.filter((t) => t.status === "failed").length;
  const totalTasks = tasks.length;
  const percent =
    totalTasks > 0 ? Math.floor((doneTasks * 100) / totalTasks) : 0;

  return {
    id,
    projectName: overrides.projectName ?? "agent-desk",
    workspacePath: overrides.workspacePath ?? "/ws/agent-desk",
    title: overrides.title ?? `Feature ${id}`,
    requirement: overrides.requirement ?? "Ship feature task flow",
    confirmed: overrides.confirmed ?? true,
    advanceMode: overrides.advanceMode ?? "confirm",
    defaultAgent: overrides.defaultAgent ?? "antigravity",
    defaultModel: overrides.defaultModel,
    autoApprove: overrides.autoApprove ?? false,
    planningRunId: overrides.planningRunId,
    planningSessionId: overrides.planningSessionId,
    planError: overrides.planError,
    activeRunId: overrides.activeRunId,
    groupId: overrides.groupId,
    tasks,
    createdAt: overrides.createdAt ?? 1_000,
    updatedAt: overrides.updatedAt ?? 2_000,
    finishedAt: overrides.finishedAt,
    progress: {
      status: overrides.status ?? "ready",
      totalTasks,
      doneTasks,
      doingTasks,
      reviewTasks,
      failedTasks,
      percent,
      currentTaskId: overrides.currentTaskId ?? null,
      currentTaskTitle: overrides.currentTaskTitle ?? null,
      activeRunStatus: overrides.activeRunStatus ?? null,
      ...overrides.progress,
    },
  };
}

test("parseFeatureRouteFromHash handles push deep-links and edge cases", () => {
  assert.deepEqual(parseFeatureRouteFromHash("#/features"), {
    isFeatures: true,
    featureId: null,
  });
  assert.deepEqual(parseFeatureRouteFromHash("#/features/"), {
    isFeatures: true,
    featureId: null,
  });
  assert.deepEqual(parseFeatureRouteFromHash("#/features?feature=feat-1"), {
    isFeatures: true,
    featureId: "feat-1",
  });
  assert.deepEqual(parseFeatureRouteFromHash("/#/features?feature=feat-1"), {
    isFeatures: true,
    featureId: "feat-1",
  });
  assert.deepEqual(
    parseFeatureRouteFromHash("  /#/features?feature=feat%20with%2Fslash  "),
    {
      isFeatures: true,
      featureId: "feat with/slash",
    }
  );
  assert.deepEqual(parseFeatureRouteFromHash("#/features?feature=%20%20"), {
    isFeatures: true,
    featureId: null,
  });
  assert.deepEqual(parseFeatureRouteFromHash("#/workflows?tab=runs"), {
    isFeatures: false,
    featureId: null,
  });
  assert.deepEqual(parseFeatureRouteFromHash("/features?feature=feat-1"), {
    isFeatures: false,
    featureId: null,
  });
  assert.deepEqual(parseFeatureRouteFromHash(""), {
    isFeatures: false,
    featureId: null,
  });
});

test("hashForFeatures encodes feature ids and omits empty ones", () => {
  assert.equal(hashForFeatures(), "#/features");
  assert.equal(hashForFeatures(null), "#/features");
  assert.equal(hashForFeatures("   "), "#/features");
  assert.equal(hashForFeatures("feat-1"), "#/features?feature=feat-1");
  assert.equal(
    hashForFeatures("feat a/b"),
    "#/features?feature=feat%20a%2Fb"
  );
  assert.deepEqual(
    parseFeatureRouteFromHash(hashForFeatures("feat a/b")),
    { isFeatures: true, featureId: "feat a/b" }
  );
});

test("isActiveFeatureStatus and computeFeatureBadgeCounts count planning as active", () => {
  const activeStatuses: FeatureStatus[] = [
    "planning",
    "waiting_confirm",
    "running",
    "paused",
  ];
  const inactiveStatuses: FeatureStatus[] = [
    "plan_failed",
    "draft",
    "done",
    "ready",
  ];

  for (const s of activeStatuses) {
    assert.equal(isActiveFeatureStatus(s), true, `expected ${s} active`);
  }
  for (const s of inactiveStatuses) {
    assert.equal(isActiveFeatureStatus(s), false, `expected ${s} inactive`);
  }

  assert.deepEqual(computeFeatureBadgeCounts(null), {
    activeCount: 0,
    waitingConfirmCount: 0,
  });

  const features = [
    makeFeature("f-plan", { status: "planning", confirmed: false }),
    makeFeature("f-wait", { status: "waiting_confirm" }),
    makeFeature("f-run", { status: "running" }),
    makeFeature("f-pause", { status: "paused" }),
    makeFeature("f-draft", { status: "draft", confirmed: false }),
    makeFeature("f-pf", { status: "plan_failed", confirmed: false }),
    makeFeature("f-ready", { status: "ready" }),
    makeFeature("f-done", { status: "done" }),
  ];

  assert.deepEqual(computeFeatureBadgeCounts(features), {
    activeCount: 4,
    waitingConfirmCount: 1,
  });
});

test("activeFeatureBanners excludes planning and sorts by priority then updatedAt DESC", () => {
  const planning = makeFeature("f-plan", {
    status: "planning",
    confirmed: false,
    planningRunId: "wfr-plan",
    updatedAt: 999,
  });
  const draft = makeFeature("f-draft", {
    status: "draft",
    confirmed: false,
    updatedAt: 900,
  });
  const done = makeFeature("f-done", { status: "done", updatedAt: 950 });
  const ready = makeFeature("f-ready", { status: "ready", updatedAt: 850 });
  const pausedNew = makeFeature("f-pause-new", {
    status: "paused",
    activeRunId: "wfr-p1",
    activeRunStatus: "paused",
    updatedAt: 500,
    tasks: [makeTask("t1", { status: "failed", latestSessionId: "s-p1", updatedAt: 500 })],
  });
  const pausedOld = makeFeature("f-pause-old", {
    status: "paused",
    activeRunId: "",
    updatedAt: 100,
    planningSessionId: "s-plan-fallback",
  });
  const runNew = makeFeature("f-run-new", {
    status: "running",
    activeRunId: "wfr-r1",
    activeRunStatus: "running",
    updatedAt: 400,
    currentTaskId: "t2",
    currentTaskTitle: "Wire UI",
    tasks: [
      makeTask("t1", { status: "done", latestSessionId: "s-old", updatedAt: 100 }),
      makeTask("t2", { status: "doing", latestSessionId: "s-doing", updatedAt: 400 }),
    ],
  });
  const runOld = makeFeature("f-run-old", {
    status: "running",
    activeRunId: "wfr-r2",
    activeRunStatus: "running",
    updatedAt: 200,
    tasks: [
      makeTask("t1", { status: "done", latestSessionId: "s-early", updatedAt: 10 }),
      makeTask("t2", { status: "todo", latestSessionId: "s-latest", updatedAt: 20 }),
    ],
  });
  const waitOld = makeFeature("f-wait-old", {
    status: "waiting_confirm",
    activeRunId: "wfr-w1",
    activeRunStatus: "waiting_checkpoint",
    updatedAt: 150,
    currentTaskId: "t1",
    currentTaskTitle: "Review API",
    tasks: [
      makeTask("t1", { status: "review", latestSessionId: "s-w1", updatedAt: 150 }),
    ],
  });
  const waitNew = makeFeature("f-wait-new", {
    status: "waiting_confirm",
    activeRunId: "",
    updatedAt: 300,
    tasks: [makeTask("t1", { status: "review", updatedAt: 300 })],
  });

  const banners = activeFeatureBanners([
    draft,
    planning,
    done,
    ready,
    pausedOld,
    runOld,
    waitOld,
    pausedNew,
    runNew,
    waitNew,
  ]);

  assert.deepEqual(
    banners.map((b) => b.featureId),
    [
      "f-wait-new",
      "f-wait-old",
      "f-run-new",
      "f-run-old",
      "f-pause-new",
      "f-pause-old",
    ]
  );

  assert.equal(banners[0].canConfirm, true);
  assert.equal(banners[0].canPause, false);
  assert.equal(banners[0].canResume, false);
  assert.equal(banners[0].latestSessionId, null);

  assert.equal(banners[1].currentTaskTitle, "Review API");
  assert.equal(banners[1].latestSessionId, "s-w1");
  assert.equal(banners[1].canConfirm, true);

  assert.equal(banners[2].currentTaskTitle, "Wire UI");
  assert.equal(banners[2].latestSessionId, "s-doing");
  assert.equal(banners[2].canPause, true);
  assert.equal(banners[2].doneTasks, 1);
  assert.equal(banners[2].totalTasks, 2);
  assert.equal(banners[2].percent, 50);

  assert.equal(banners[3].latestSessionId, "s-latest");
  assert.equal(banners[4].canResume, true);
  assert.equal(banners[5].canResume, false);
  assert.equal(banners[5].latestSessionId, "s-plan-fallback");
});

test("filterFeatures matches Desktop GPUI project and status semantics", () => {
  const alphaActive = makeFeature("a-act", {
    workspacePath: "/ws/Alpha/",
    status: "planning",
    confirmed: false,
  });
  const alphaDraft = makeFeature("a-draft", {
    workspacePath: "/ws/alpha",
    status: "draft",
    confirmed: false,
  });
  const betaPlanFailed = makeFeature("b-pf", {
    workspacePath: "/ws/beta",
    status: "plan_failed",
    confirmed: false,
  });
  const betaDone = makeFeature("b-done", {
    workspacePath: "/ws/beta",
    status: "done",
  });
  const alphaReady = makeFeature("a-ready", {
    workspacePath: "/ws/alpha",
    status: "ready",
  });
  const list = [alphaActive, alphaDraft, betaPlanFailed, betaDone, alphaReady];

  assert.deepEqual(
    filterFeatures(list, { statusFilter: "all" }).map((f) => f.id),
    ["a-act", "a-draft", "b-pf", "b-done", "a-ready"]
  );
  assert.deepEqual(
    filterFeatures(list, { statusFilter: "active" }).map((f) => f.id),
    ["a-act"]
  );
  assert.deepEqual(
    filterFeatures(list, { statusFilter: "draft" }).map((f) => f.id),
    ["a-draft", "b-pf"]
  );
  assert.deepEqual(
    filterFeatures(list, { statusFilter: "done" }).map((f) => f.id),
    ["b-done"]
  );
  assert.deepEqual(
    filterFeatures(list, {
      projectWorkspacePath: "  /ws/alpha  ",
      statusFilter: "all",
    }).map((f) => f.id),
    ["a-act", "a-draft", "a-ready"]
  );
});

test("activeCheckpointReviewTaskId selects single checkpoint task among multiple review tasks", () => {
  const feature = makeFeature("f-cp", {
    activeRunId: "wfr-cp-1",
    activeRunStatus: "waiting_checkpoint",
    status: "waiting_confirm",
    currentTaskId: "t2",
    tasks: [
      makeTask("t1", { status: "review", order: 0 }),
      makeTask("t2", { status: "review", order: 1 }),
    ],
  });

  // Prioritizes progress.currentTaskId when it points to a review task.
  assert.equal(activeCheckpointReviewTaskId(feature), "t2");

  // Falls back to first review task if currentTaskId is null or not in review.
  const fallback = makeFeature("f-cp-2", {
    activeRunId: "wfr-cp-1",
    activeRunStatus: "waiting_checkpoint",
    status: "waiting_confirm",
    currentTaskId: "t3",
    tasks: [
      makeTask("t1", { status: "review", order: 0 }),
      makeTask("t2", { status: "review", order: 1 }),
      makeTask("t3", { status: "doing", order: 2 }),
    ],
  });
  assert.equal(activeCheckpointReviewTaskId(fallback), "t1");

  // Returns null if activeRunId is empty or run is not waiting at checkpoint.
  assert.equal(
    activeCheckpointReviewTaskId(
      makeFeature("f-no-run", {
        activeRunId: "  ",
        activeRunStatus: "waiting_checkpoint",
        tasks: [makeTask("t1", { status: "review" })],
      })
    ),
    null
  );
  assert.equal(
    activeCheckpointReviewTaskId(
      makeFeature("f-not-cp", {
        activeRunId: "wfr-1",
        activeRunStatus: "running",
        tasks: [makeTask("t1", { status: "review" })],
      })
    ),
    null
  );
  assert.equal(activeCheckpointReviewTaskId(null), null);
});

test("canRunTaskRow and canEditTaskStatusRow enforce action guards", () => {
  const runnable: FeatureTaskStatus[] = ["todo", "reopen", "failed", "review"];
  for (const s of runnable) {
    assert.equal(canRunTaskRow(false, false, s), true, `${s} should run`);
    assert.equal(canRunTaskRow(true, false, s), false, `${s} busy`);
    assert.equal(canRunTaskRow(false, true, s), false, `${s} runBusy`);
  }
  assert.equal(canRunTaskRow(false, false, "doing"), false);
  assert.equal(canRunTaskRow(false, false, "done"), false);
  assert.equal(canRunTaskRow(false, false, "draft"), false);

  assert.equal(canEditTaskStatusRow(false, false), true);
  assert.equal(canEditTaskStatusRow(false, true), false);
  assert.equal(canEditTaskStatusRow(true, false), false);
  assert.equal(canEditTaskStatusRow(true, true), false);
});

test("canCancelFeature, canPauseFeature, canResumeFeature ignore stale planningRunId", () => {
  const planning = makeFeature("f-plan", {
    status: "planning",
    confirmed: false,
    planningRunId: "wfr-plan-live",
  });
  assert.equal(canCancelFeature(planning), true);
  assert.equal(canPauseFeature(planning), false);
  assert.equal(canResumeFeature(planning), false);

  const stalePlanFailed = makeFeature("f-stale", {
    status: "plan_failed",
    confirmed: false,
    planningRunId: "wfr-plan-stale",
    activeRunId: "",
    activeRunStatus: "failed",
  });
  assert.equal(canCancelFeature(stalePlanFailed), false);
  assert.equal(canPauseFeature(stalePlanFailed), false);
  assert.equal(canResumeFeature(stalePlanFailed), false);

  const stalePlanReady = makeFeature("f-stale-ready", {
    status: "ready",
    planningRunId: "wfr-plan-stale",
    activeRunId: "wfr-old",
    activeRunStatus: "completed",
  });
  assert.equal(canCancelFeature(stalePlanReady), false);

  const running = makeFeature("f-run", {
    status: "running",
    activeRunId: "wfr-1",
    activeRunStatus: "running",
  });
  assert.equal(canCancelFeature(running), true);
  assert.equal(canPauseFeature(running), true);
  assert.equal(canResumeFeature(running), false);

  const waitingCp = makeFeature("f-cp", {
    status: "waiting_confirm",
    activeRunId: "wfr-2",
    activeRunStatus: "waiting_checkpoint",
  });
  assert.equal(canCancelFeature(waitingCp), true);
  assert.equal(canPauseFeature(waitingCp), false);
  assert.equal(canResumeFeature(waitingCp), false);

  const paused = makeFeature("f-pause", {
    status: "paused",
    activeRunId: "wfr-3",
    activeRunStatus: "paused",
  });
  assert.equal(canCancelFeature(paused), true);
  assert.equal(canPauseFeature(paused), false);
  assert.equal(canResumeFeature(paused), true);
  assert.equal(canCancelFeature(null), false);
});

test("validateNewFeatureDraft and validateTaskDraft enforce blank, NUL, and 160 Unicode char cap", () => {
  assert.equal(MAX_FEATURE_TITLE_CHARS, 160);
  assert.equal(MAX_TASK_TITLE_CHARS, 160);

  // Emoji counts as 1 Unicode scalar char (Array.from), not 2 UTF-16 units.
  const emoji160 = "🚀".repeat(160);
  const emoji161 = "🚀".repeat(161);

  assert.equal(
    validateNewFeatureDraft({
      workspacePath: "/ws/demo",
      title: emoji160,
      requirement: "Build login",
    }),
    null
  );
  assert.equal(
    validateNewFeatureDraft({
      workspacePath: "/ws/demo",
      title: "",
      requirement: "Auto title from requirement",
    }),
    null
  );
  assert.ok(
    validateNewFeatureDraft({
      workspacePath: "   ",
      requirement: "Build login",
    })
  );
  assert.ok(
    validateNewFeatureDraft({
      workspacePath: "/ws/demo",
      requirement: "   ",
    })
  );
  assert.ok(
    validateNewFeatureDraft({
      workspacePath: "/ws/demo",
      title: emoji161,
      requirement: "Build login",
    })
  );
  assert.ok(
    validateNewFeatureDraft({
      workspacePath: "/ws/demo",
      title: "Bad\0title",
      requirement: "Build login",
    })
  );
  assert.ok(
    validateNewFeatureDraft({
      workspacePath: "/ws/demo",
      requirement: "Bad\0req",
    })
  );

  assert.equal(
    validateTaskDraft({ title: emoji160, description: "Desc" }),
    null
  );
  assert.ok(validateTaskDraft({ title: "   " }));
  assert.ok(validateTaskDraft({ title: emoji161 }));
  assert.ok(validateTaskDraft({ title: "Task\0bad" }));
  assert.ok(validateTaskDraft({ title: "Task", description: "Desc\0bad" }));
  assert.ok(validateTaskDraft({ title: "Task", model: "m\0bad" }));
});

test("computeReorderedTaskIds swaps adjacent tasks without mutating input", () => {
  const tasks = [makeTask("t1"), makeTask("t2"), makeTask("t3")];
  assert.equal(computeReorderedTaskIds(tasks, "t1", "up"), null);
  assert.equal(computeReorderedTaskIds(tasks, "t3", "down"), null);
  assert.equal(computeReorderedTaskIds(tasks, "missing", "up"), null);
  assert.deepEqual(computeReorderedTaskIds(tasks, "t2", "up"), [
    "t2",
    "t1",
    "t3",
  ]);
  assert.deepEqual(computeReorderedTaskIds(tasks, "t2", "down"), [
    "t1",
    "t3",
    "t2",
  ]);
  assert.deepEqual(
    tasks.map((t) => t.id),
    ["t1", "t2", "t3"]
  );
});

test("Vietnamese display label helpers cover every enum variant", () => {
  const featureStatuses: FeatureStatus[] = [
    "planning",
    "plan_failed",
    "draft",
    "waiting_confirm",
    "running",
    "paused",
    "done",
    "ready",
  ];
  for (const s of featureStatuses) {
    assert.ok(featureStatusLabel(s).length > 0);
  }
  assert.equal(featureStatusLabel("waiting_confirm"), "Chờ xác nhận");
  assert.equal(featureStatusLabel("running"), "Đang chạy");
  assert.equal(featureStatusLabel("planning"), "Đang phân tích");

  const taskStatuses: FeatureTaskStatus[] = [
    "draft",
    "todo",
    "reopen",
    "doing",
    "review",
    "done",
    "failed",
  ];
  for (const s of taskStatuses) {
    assert.ok(featureTaskStatusLabel(s).length > 0);
  }
  assert.equal(featureTaskStatusLabel("review"), "Chờ duyệt");
  assert.equal(featureTaskStatusLabel("doing"), "Đang làm");

  const modes: FeatureAdvanceMode[] = ["auto", "confirm"];
  for (const m of modes) {
    assert.ok(featureAdvanceModeLabel(m).length > 0);
  }
  assert.notEqual(
    featureAdvanceModeLabel("auto"),
    featureAdvanceModeLabel("confirm")
  );
});

test("flat FeatureView fits StateResponse.features without nested .feature wrapper", () => {
  const view = makeFeature("feat-flat", {
    title: "Flat shape",
    status: "waiting_confirm",
    tasks: [makeTask("ftask-1", { status: "review" })],
  });
  assert.equal("feature" in view, false);
  assert.equal(view.id, "feat-flat");
  assert.equal(view.progress.status, "waiting_confirm");

  const partialState: Pick<StateResponse, "features"> = { features: [view] };
  assert.equal(partialState.features?.[0].id, "feat-flat");
});

test("all 17 /api/features* client functions issue exact methods, paths, and payloads", async () => {
  interface CapturedCall {
    url: string;
    method: string;
    rawBody: string | undefined;
  }
  const calls: CapturedCall[] = [];
  const origFetch = globalThis.fetch;
  globalThis.fetch = (async (
    input: string | URL | Request,
    init?: RequestInit
  ) => {
    const url = typeof input === "string" ? input : input.toString();
    calls.push({
      url,
      method: init?.method ?? "GET",
      rawBody: typeof init?.body === "string" ? init.body : undefined,
    });
    const body = url.endsWith("/api/features") && (init?.method ?? "GET") === "GET"
      ? { features: [] }
      : url.includes("?project=")
        ? { features: [] }
        : init?.method === "DELETE" && !url.includes("/tasks/")
          ? { ok: true }
          : makeFeature("feat-1");
    return new Response(JSON.stringify(body), {
      status: 200,
      headers: { "Content-Type": "application/json" },
    });
  }) as typeof fetch;

  try {
    await listFeatures();
    await listFeatures("agent desk");
    await createFeature({
      workspacePath: "/ws/a",
      requirement: "Req",
      autoPlan: true,
    });
    await getFeature("feat/1");
    await updateFeature("feat/1", { title: "New", advanceMode: "auto" });
    await deleteFeature("feat/1");
    await planFeature("feat/1", { note: "Retry" });
    await confirmFeature("feat/1");
    await addFeatureTask("feat/1", { title: "T1", description: "D1" });
    const clearAgentPatch: UpdateTaskInput = { agentType: null };
    await updateFeatureTask("feat/1", "t/1", clearAgentPatch);
    await deleteFeatureTask("feat/1", "t/1");
    await reorderFeatureTasks("feat/1", ["t2", "t1"]);
    await runFeature("feat/1", {
      advanceMode: "confirm",
      startFromTaskId: "t1",
    });
    await runFeatureTask("feat/1", "t/1", { advanceMode: "auto" });
    await pauseFeature("feat/1");
    await resumeFeature("feat/1", { action: "retry", retrySessionMode: "new" });
    await cancelFeature("feat/1", { stopActiveSession: true });
    await decideFeatureCheckpoint("feat/1", {
      action: "continue",
      note: "Looks good",
    });
  } finally {
    globalThis.fetch = origFetch;
  }

  assert.equal(calls.length, 18);
  assert.deepEqual(
    calls.map((c) => [c.method, c.url]),
    [
      ["GET", "/api/features"],
      ["GET", "/api/features?project=agent+desk"],
      ["POST", "/api/features"],
      ["GET", "/api/features/feat%2F1"],
      ["PATCH", "/api/features/feat%2F1"],
      ["DELETE", "/api/features/feat%2F1"],
      ["POST", "/api/features/feat%2F1/plan"],
      ["POST", "/api/features/feat%2F1/confirm"],
      ["POST", "/api/features/feat%2F1/tasks"],
      ["PATCH", "/api/features/feat%2F1/tasks/t%2F1"],
      ["DELETE", "/api/features/feat%2F1/tasks/t%2F1"],
      ["POST", "/api/features/feat%2F1/tasks/reorder"],
      ["POST", "/api/features/feat%2F1/run"],
      ["POST", "/api/features/feat%2F1/tasks/t%2F1/run"],
      ["POST", "/api/features/feat%2F1/pause"],
      ["POST", "/api/features/feat%2F1/resume"],
      ["POST", "/api/features/feat%2F1/cancel"],
      ["POST", "/api/features/feat%2F1/checkpoint"],
    ]
  );

  // Confirm `agentType: null` is preserved on the wire to clear override.
  assert.equal(calls[9].rawBody, '{"agentType":null}');
  assert.equal(calls[11].rawBody, '{"taskIds":["t2","t1"]}');
  assert.equal(calls[16].rawBody, '{"stopActiveSession":true}');
  assert.equal(
    calls[17].rawBody,
    '{"action":"continue","note":"Looks good"}'
  );
  // Confirm Vietnamese error message formatting for feature error codes.
  assert.ok(
    formatApiError(
      new ApiRequestError(409, "busy", "feature_busy"),
      "fallback"
    ).includes("Feature")
  );
});

test("upsertFeatureInList inserts, replaces, promotes active, sorts accurately, and does not mutate", () => {
  const doneNew = makeFeature("feat-done", { status: "done", updatedAt: 9_000 });
  const draftLower = makeFeature("feat-a", {
    status: "draft",
    confirmed: false,
    updatedAt: 5_000,
  });
  const draftUpper = makeFeature("feat-B", {
    status: "plan_failed",
    confirmed: false,
    updatedAt: 5_000,
  });
  const runningOld = makeFeature("feat-run", {
    status: "running",
    updatedAt: 1_000,
  });

  // Insert into empty list.
  assert.deepEqual(
    upsertFeatureInList([], doneNew).map((f) => f.id),
    ["feat-done"]
  );

  // Build list through sequential inserts and verify active-first, updatedAt DESC, code-unit id ASC.
  const input = [draftLower, doneNew, draftUpper];
  const snapshotBefore = input.map((f) => `${f.id}:${f.progress.status}:${f.updatedAt}`);

  const withActive = upsertFeatureInList(input, runningOld);
  assert.notEqual(withActive, input);
  assert.deepEqual(
    input.map((f) => `${f.id}:${f.progress.status}:${f.updatedAt}`),
    snapshotBefore
  );
  // Active runningOld (ts 1000) beats doneNew (ts 9000); "feat-B" < "feat-a" in code-unit order.
  assert.deepEqual(
    withActive.map((f) => f.id),
    ["feat-run", "feat-done", "feat-B", "feat-a"]
  );

  // Replace existing non-active feature, promoting it to active waiting_confirm.
  const promotedDraft = makeFeature("feat-a", {
    status: "waiting_confirm",
    title: "Promoted",
    updatedAt: 2_000,
  });
  const withPromoted = upsertFeatureInList(withActive, promotedDraft);
  assert.deepEqual(
    withActive.map((f) => `${f.id}:${f.progress.status}`),
    [
      "feat-run:running",
      "feat-done:done",
      "feat-B:plan_failed",
      "feat-a:draft",
    ]
  );
  assert.deepEqual(
    withPromoted.map((f) => f.id),
    ["feat-a", "feat-run", "feat-done", "feat-B"]
  );
  assert.equal(withPromoted[0].title, "Promoted");
  assert.equal(withPromoted.length, 4);

  // Demote active feature to done and verify it moves after remaining active items.
  const demotedRun = makeFeature("feat-run", {
    status: "done",
    updatedAt: 8_000,
  });
  const withDemoted = upsertFeatureInList(withPromoted, demotedRun);
  assert.deepEqual(
    withDemoted.map((f) => f.id),
    ["feat-a", "feat-done", "feat-run", "feat-B"]
  );

  // Tie-break two active features with same updatedAt by code-unit id ASC.
  const planningUpper = makeFeature("feat-A", {
    status: "planning",
    confirmed: false,
    updatedAt: 2_000,
  });
  const withTie = upsertFeatureInList(withDemoted, planningUpper);
  assert.deepEqual(
    withTie.map((f) => f.id),
    ["feat-A", "feat-a", "feat-done", "feat-run", "feat-B"]
  );
});

test("removeFeatureFromList removes matching id without mutating input", () => {
  const f1 = makeFeature("feat-1", { status: "running", updatedAt: 3_000 });
  const f2 = makeFeature("feat-2", { status: "done", updatedAt: 2_000 });
  const input = [f1, f2];

  const removed = removeFeatureFromList(input, "feat-1");
  assert.notEqual(removed, input);
  assert.deepEqual(
    input.map((f) => f.id),
    ["feat-1", "feat-2"]
  );
  assert.deepEqual(
    removed.map((f) => f.id),
    ["feat-2"]
  );

  const missing = removeFeatureFromList(input, "feat-missing");
  assert.notEqual(missing, input);
  assert.deepEqual(
    missing.map((f) => f.id),
    ["feat-1", "feat-2"]
  );
});

test("normalizeExecutionPolicy clamps concurrency and detects default", () => {
  const def = normalizeExecutionPolicy({});
  assert.equal(isDefaultExecutionPolicy(def), true);
  assert.equal(def.autonomyLevel, "bounded");
  assert.equal(def.maxConcurrency, 3);

  const clamped = normalizeExecutionPolicy({ maxConcurrency: 99, autonomyLevel: "high" });
  assert.equal(clamped.maxConcurrency, 6);
  assert.equal(isDefaultExecutionPolicy(clamped), false);
});

test("computeFallbackWaves and resolveFeatureWaves handle parallel DAG and cycles", () => {
  const tasks = [
    { ...makeTask("a"), dependsOn: [] },
    { ...makeTask("b"), dependsOn: [] },
    { ...makeTask("c"), dependsOn: ["a", "b"] },
  ];
  assert.deepEqual(computeFallbackWaves(tasks), [[0, 1], [2]]);
  assert.deepEqual(resolveFeatureWaves(tasks, [[0, 1], [2]]), [[0, 1], [2]]);
  assert.deepEqual(resolveFeatureWaves(tasks, [[0], [0, 1]]), [[0, 1], [2]]);

  const cyclic = [
    { ...makeTask("a"), dependsOn: ["b"] },
    { ...makeTask("b"), dependsOn: ["a"] },
  ];
  assert.deepEqual(computeFallbackWaves(cyclic), [[0], [1]]);
});
