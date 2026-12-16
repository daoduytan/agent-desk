import test from "node:test";
import assert from "node:assert/strict";
import { ApiRequestError, formatApiError } from "../src/api.ts";
import { parseRouteFromHash } from "../src/lib/subagents.ts";
import {
  appendVariableToken,
  buildCheckpointDecisionPayload,
  buildStartWorkflowRunInput,
  buildWorkflowTemplateInput,
  countActiveWorkflowRuns,
  filterWorkflowRuns,
  getActiveWorkflowForSession,
  getCheckpointRetryTargets,
  getLatestCheckpointPreviewOutput,
  getWorkflowRunDetailActions,
  hashForWorkflows,
  isActiveWorkflowRun,
  isSessionLockedByWorkflow,
  parseWorkflowRouteFromHash,
  validateWorkflowSteps,
  workflowRunProgressLabel,
  workflowRunStatusLabel,
  workflowSessionModeLabel,
} from "../src/lib/workflows.ts";
import type { WorkflowRun, WorkflowStepRun, WorkflowStepSpec } from "../src/types.ts";

function makeStepRun(overrides: Partial<WorkflowStepRun> = {}): WorkflowStepRun {
  return {
    id: "wfs-1",
    title: "Implement",
    kind: "agent_prompt",
    prompt: "Do work",
    sessionMode: "continue",
    status: "pending",
    attempts: 0,
    ...overrides,
  };
}

function makeRun(overrides: Partial<WorkflowRun> = {}): WorkflowRun {
  return {
    id: "wfr-1",
    name: "Feature Flow",
    nodeId: "mac-mini-local",
    projectName: "agent-desk",
    workspacePath: "/tmp/agent-desk",
    defaultAgent: "antigravity",
    autoApprove: false,
    status: "running",
    currentStepIndex: 0,
    waitingCurrentTurn: false,
    currentSessionId: "sess-1",
    sessionIds: ["sess-1"],
    steps: [
      makeStepRun({
        id: "wfs-1",
        title: "Plan",
        status: "running",
        sessionId: "sess-1",
      }),
    ],
    createdAt: 1700000000000,
    updatedAt: 1700000001000,
    ...overrides,
  };
}

test("parseWorkflowRouteFromHash and hashForWorkflows parse deep links without session route conflict", () => {
  assert.deepEqual(parseWorkflowRouteFromHash(""), {
    isWorkflows: false,
    tab: "runs",
    runId: null,
  });
  assert.deepEqual(parseWorkflowRouteFromHash("#/"), {
    isWorkflows: false,
    tab: "runs",
    runId: null,
  });
  assert.deepEqual(parseWorkflowRouteFromHash("#/session/sess-1"), {
    isWorkflows: false,
    tab: "runs",
    runId: null,
  });
  assert.deepEqual(parseWorkflowRouteFromHash("#/session/sess-1/subagent/sub-2"), {
    isWorkflows: false,
    tab: "runs",
    runId: null,
  });

  assert.deepEqual(parseWorkflowRouteFromHash("#/workflows"), {
    isWorkflows: true,
    tab: "runs",
    runId: null,
  });
  assert.deepEqual(parseWorkflowRouteFromHash("#/workflows/"), {
    isWorkflows: true,
    tab: "runs",
    runId: null,
  });
  assert.deepEqual(parseWorkflowRouteFromHash("#/workflows?tab=templates"), {
    isWorkflows: true,
    tab: "templates",
    runId: null,
  });
  assert.deepEqual(parseWorkflowRouteFromHash("#/workflows?tab=runs&run=wfr-1"), {
    isWorkflows: true,
    tab: "runs",
    runId: "wfr-1",
  });
  assert.deepEqual(parseWorkflowRouteFromHash("#/workflows?run=wfr%209"), {
    isWorkflows: true,
    tab: "runs",
    runId: "wfr 9",
  });
  assert.deepEqual(parseWorkflowRouteFromHash("#/workflows?tab=unknown&run="), {
    isWorkflows: true,
    tab: "runs",
    runId: null,
  });

  // Ensure existing session route parser ignores workflow routes cleanly.
  assert.deepEqual(parseRouteFromHash("#/workflows?tab=runs&run=wfr-1"), {
    sessionId: null,
    subagentId: null,
  });

  assert.equal(hashForWorkflows(), "#/workflows");
  assert.equal(hashForWorkflows({ tab: "runs" }), "#/workflows");
  assert.equal(hashForWorkflows({ tab: "templates" }), "#/workflows?tab=templates");
  assert.equal(
    hashForWorkflows({ tab: "runs", runId: "wfr-1" }),
    "#/workflows?tab=runs&run=wfr-1"
  );
  assert.equal(
    hashForWorkflows({ runId: "wfr/special" }),
    "#/workflows?tab=runs&run=wfr%2Fspecial"
  );
});

test("getActiveWorkflowForSession prioritizes currentSessionId and ignores terminal runs", () => {
  const completed = makeRun({
    id: "wfr-done",
    status: "completed",
    currentSessionId: "sess-1",
    sessionIds: ["sess-1"],
  });
  const historyMatch = makeRun({
    id: "wfr-hist",
    status: "paused",
    currentSessionId: "sess-2",
    sessionIds: ["sess-1", "sess-2"],
  });
  const currentMatch = makeRun({
    id: "wfr-curr",
    status: "waiting_checkpoint",
    currentSessionId: "sess-1",
    sessionIds: ["sess-0", "sess-1"],
  });
  const stepTargetMatch = makeRun({
    id: "wfr-wait-target",
    status: "running",
    currentSessionId: "",
    waitingTargetSessionId: "sess-3",
    sessionIds: [],
  });

  assert.equal(
    getActiveWorkflowForSession([completed, historyMatch, currentMatch], "sess-1")?.id,
    "wfr-curr"
  );
  assert.equal(
    getActiveWorkflowForSession([completed, historyMatch], "sess-1")?.id,
    "wfr-hist"
  );
  assert.equal(
    getActiveWorkflowForSession([stepTargetMatch], "sess-3")?.id,
    "wfr-wait-target"
  );
  assert.equal(getActiveWorkflowForSession([completed], "sess-1"), null);
  assert.equal(getActiveWorkflowForSession([currentMatch], "   "), null);
});

test("isSessionLockedByWorkflow locks ONLY when running step executes on session and unlocks on checkpoint/pause/waitingCurrentTurn", () => {
  const runningStep = makeRun({
    status: "running",
    waitingCurrentTurn: false,
    currentStepIndex: 0,
    currentSessionId: "sess-1",
    steps: [
      makeStepRun({
        id: "wfs-1",
        kind: "agent_prompt",
        status: "running",
        sessionId: "sess-1",
      }),
    ],
  });
  assert.equal(isSessionLockedByWorkflow(runningStep, "sess-1"), true);
  assert.equal(isSessionLockedByWorkflow([runningStep], "sess-1"), true);
  assert.equal(isSessionLockedByWorkflow(runningStep, "sess-other"), false);

  const waitingCurrentTurn = makeRun({
    status: "running",
    waitingCurrentTurn: true,
    currentStepIndex: -1,
    currentSessionId: "sess-1",
    steps: [makeStepRun({ status: "pending", sessionId: "" })],
  });
  assert.equal(isSessionLockedByWorkflow(waitingCurrentTurn, "sess-1"), false);

  const waitingTarget = makeRun({
    status: "running",
    waitingCurrentTurn: false,
    waitingTargetSessionId: "sess-1",
    currentStepIndex: 0,
    currentSessionId: "sess-1",
    steps: [makeStepRun({ status: "waiting", sessionId: "sess-1" })],
  });
  assert.equal(isSessionLockedByWorkflow(waitingTarget, "sess-1"), false);

  const waitingCheckpoint = makeRun({
    status: "waiting_checkpoint",
    currentStepIndex: 1,
    currentSessionId: "sess-1",
    steps: [
      makeStepRun({ id: "wfs-1", status: "completed", sessionId: "sess-1" }),
      makeStepRun({ id: "wfs-2", kind: "checkpoint", status: "waiting" }),
    ],
  });
  assert.equal(isSessionLockedByWorkflow(waitingCheckpoint, "sess-1"), false);

  const paused = makeRun({
    status: "paused",
    currentStepIndex: 0,
    currentSessionId: "sess-1",
    steps: [makeStepRun({ status: "running", sessionId: "sess-1" })],
  });
  assert.equal(isSessionLockedByWorkflow(paused, "sess-1"), false);

  const initializingNewStep = makeRun({
    status: "running",
    waitingCurrentTurn: false,
    currentStepIndex: 1,
    currentSessionId: "sess-1",
    steps: [
      makeStepRun({ id: "wfs-0", status: "completed", sessionId: "sess-1" }),
      makeStepRun({
        id: "wfs-1",
        kind: "agent_prompt",
        sessionMode: "new",
        status: "running",
        sessionId: "",
      }),
    ],
  });
  assert.equal(isSessionLockedByWorkflow(initializingNewStep, "sess-1"), false);

  const initializingNewSubStep = makeRun({
    status: "running",
    waitingCurrentTurn: false,
    currentStepIndex: 1,
    currentSessionId: "sess-1",
    steps: [
      makeStepRun({ id: "wfs-0", status: "completed", sessionId: "sess-1" }),
      makeStepRun({
        id: "wfs-1",
        kind: "agent_prompt",
        sessionMode: "new_sub",
        status: "running",
        sessionId: "",
      }),
    ],
  });
  assert.equal(isSessionLockedByWorkflow(initializingNewSubStep, "sess-1"), false);
});

test("getCheckpointRetryTargets lists only prior agent_prompt steps when waiting at a checkpoint", () => {
  const run = makeRun({
    status: "waiting_checkpoint",
    currentStepIndex: 3,
    steps: [
      makeStepRun({ id: "s0", title: "Analyze", kind: "agent_prompt", status: "completed" }),
      makeStepRun({ id: "s1", title: "Early gate", kind: "checkpoint", status: "completed" }),
      makeStepRun({
        id: "s2",
        title: "",
        kind: "agent_prompt",
        sessionMode: "new_sub",
        status: "completed",
      }),
      makeStepRun({ id: "s3", title: "Approve PR", kind: "checkpoint", status: "waiting" }),
      makeStepRun({ id: "s4", title: "Push", kind: "agent_prompt", status: "pending" }),
    ],
  });

  assert.deepEqual(getCheckpointRetryTargets(run), [
    { index: 0, label: "Bước 1: Analyze" },
    { index: 2, label: "Bước 3: Phiên con" },
  ]);

  assert.deepEqual(
    getCheckpointRetryTargets({ ...run, status: "running" }),
    []
  );
  assert.deepEqual(
    getCheckpointRetryTargets({ ...run, currentStepIndex: 4 }),
    []
  );
});

test("buildCheckpointDecisionPayload emits canonical action payload matching server contract", () => {
  assert.deepEqual(
    buildCheckpointDecisionPayload({
      action: "continue",
      note: "  LGTM  ",
    }),
    {
      action: "continue",
      note: "LGTM",
    }
  );

  const retryPayload = buildCheckpointDecisionPayload({
    action: "retry",
    targetStepIndex: 1,
    retrySessionMode: "new",
    note: "Fix edge case",
  });
  assert.deepEqual(retryPayload, {
    action: "retry",
    targetStepIndex: 1,
    retrySessionMode: "new",
    note: "Fix edge case",
  });
  assert.equal("decision" in retryPayload, false);

  assert.deepEqual(
    buildCheckpointDecisionPayload({
      action: "cancel",
      note: "   ",
    }),
    { action: "cancel" }
  );
});

test("workflow helpers filter active runs, compute detail actions, validate steps, and map error codes", () => {
  const activeRun = makeRun({ id: "wfr-a", status: "running" });
  const pausedRun = makeRun({
    id: "wfr-b",
    status: "paused",
    currentStepIndex: 0,
    steps: [makeStepRun({ status: "pending" })],
  });
  const doneRun = makeRun({ id: "wfr-c", status: "completed" });

  assert.equal(isActiveWorkflowRun(activeRun), true);
  assert.equal(isActiveWorkflowRun(pausedRun), true);
  assert.equal(isActiveWorkflowRun(doneRun), false);
  assert.equal(countActiveWorkflowRuns([activeRun, pausedRun, doneRun]), 2);
  assert.deepEqual(
    filterWorkflowRuns([activeRun, pausedRun, doneRun], "active").map((r) => r.id),
    ["wfr-a", "wfr-b"]
  );
  assert.deepEqual(
    filterWorkflowRuns([activeRun, pausedRun, doneRun], "all").map((r) => r.id),
    ["wfr-a", "wfr-b", "wfr-c"]
  );

  assert.deepEqual(getWorkflowRunDetailActions(pausedRun), {
    canDirectResume: false,
    canRetryModes: true,
    canSkip: true,
  });
  assert.deepEqual(
    getWorkflowRunDetailActions(
      makeRun({
        id: "wfr-completed-step",
        status: "paused",
        currentStepIndex: 0,
        steps: [makeStepRun({ status: "completed" })],
      })
    ),
    {
      canDirectResume: true,
      canRetryModes: false,
      canSkip: false,
    }
  );
  assert.deepEqual(
    getWorkflowRunDetailActions(
      makeRun({
        id: "wfr-skipped-step",
        status: "failed",
        currentStepIndex: 0,
        steps: [makeStepRun({ status: "skipped" })],
      })
    ),
    {
      canDirectResume: true,
      canRetryModes: false,
      canSkip: false,
    }
  );
  assert.equal(getWorkflowRunDetailActions(activeRun), null);

  assert.equal(workflowRunStatusLabel("waiting_checkpoint"), "Chờ duyệt");
  assert.equal(workflowSessionModeLabel("new_sub"), "Phiên con");
  assert.equal(
    workflowRunProgressLabel({
      status: "running",
      waitingCurrentTurn: true,
      currentStepIndex: -1,
      steps: [makeStepRun(), makeStepRun()],
    }),
    "Chờ lượt hiện tại (2 bước)"
  );

  assert.equal(appendVariableToken("Implement", "{{title}}"), "Implement {{title}}");
  assert.equal(appendVariableToken("Plan:\n", "{{prev_output}}"), "Plan:\n{{prev_output}}");

  const tplExistingSteps: WorkflowStepSpec[] = [
    {
      id: "",
      kind: "agent_prompt",
      sessionMode: "existing",
      targetSessionId: "s-1",
      prompt: "Run",
    },
  ];
  assert.match(validateWorkflowSteps(tplExistingSteps, true) ?? "", /template/i);
  assert.equal(
    validateWorkflowSteps(
      [{ id: "", kind: "agent_prompt", sessionMode: "new", prompt: "Inspect {{title}}" }],
      true
    ),
    null
  );

  assert.match(
    formatApiError(new ApiRequestError(409, "raw", "session_in_workflow"), "fallback"),
    /workflow/i
  );
  assert.match(
    formatApiError(new ApiRequestError(409, "raw", "session_locked_by_workflow"), "fallback"),
    /tạm dừng/i
  );
  assert.match(
    formatApiError(new ApiRequestError(409, "raw", "session_has_queue"), "fallback"),
    /hàng chờ/i
  );
  assert.match(
    formatApiError(new ApiRequestError(409, "raw", "session_active"), "fallback"),
    /đang chạy/i
  );
});

test("buildWorkflowTemplateInput, buildStartWorkflowRunInput, and checkpoint preview cover edge cases", () => {
  const tplRes = buildWorkflowTemplateInput({
    name: "  Build & Check  ",
    description: "Run checks",
    defaultProjectName: "agent-desk",
    autoApprove: true,
    steps: [
      {
        id: "s1",
        title: "Build",
        kind: "agent_prompt",
        sessionMode: "new",
        prompt: "Build {{title}}",
        model: "sonnet",
      },
      {
        id: "",
        title: "Review",
        kind: "checkpoint",
      },
    ],
  });
  assert.equal(tplRes.error, undefined);
  assert.deepEqual(tplRes.input, {
    name: "Build & Check",
    description: "Run checks",
    defaultProjectName: "agent-desk",
    autoApprove: true,
    steps: [
      {
        id: "s1",
        title: "Build",
        kind: "agent_prompt",
        prompt: "Build {{title}}",
        sessionMode: "new",
        model: "sonnet",
      },
      {
        title: "Review",
        kind: "checkpoint",
      },
    ],
  });

  const missingWs = buildStartWorkflowRunInput({
    mode: "template",
    templateId: "wft-1",
    templates: [
      {
        id: "wft-1",
        name: "Tpl",
        autoApprove: false,
        steps: [{ kind: "agent_prompt", prompt: "hi" }],
        createdAt: 1,
        updatedAt: 1,
      },
    ],
    customSteps: [],
    workspacePath: "  ",
    autoApprove: false,
  });
  assert.match(missingWs.error ?? "", /workspace/i);

  const customRun = buildStartWorkflowRunInput({
    mode: "custom",
    templates: [],
    customSteps: [
      { kind: "agent_prompt", sessionMode: "new_sub", prompt: "Review {{description}}" },
    ],
    name: "Custom Flow",
    workspacePath: "/tmp/my-repo",
    attachSessionId: "sess-1",
    sessionTitle: "Review sub",
    autoApprove: true,
    inputTitle: "T",
    inputDescription: "D",
  });
  assert.equal(customRun.error, undefined);
  assert.deepEqual(customRun.input, {
    name: "Custom Flow",
    workspacePath: "/tmp/my-repo",
    projectName: "my-repo",
    attachSessionId: "sess-1",
    sessionTitle: "Review sub",
    autoApprove: true,
    inputTitle: "T",
    inputDescription: "D",
    steps: [
      {
        kind: "agent_prompt",
        prompt: "Review {{description}}",
        sessionMode: "new_sub",
      },
    ],
  });

  const runWaitTurn = makeRun({
    status: "paused",
    waitingCurrentTurn: true,
    currentStepIndex: -1,
  });
  assert.deepEqual(getWorkflowRunDetailActions(runWaitTurn), {
    canDirectResume: true,
    canRetryModes: false,
    canSkip: false,
  });

  const runWithPreview = makeRun({
    status: "waiting_checkpoint",
    currentStepIndex: 2,
    steps: [
      makeStepRun({
        id: "s0",
        kind: "agent_prompt",
        status: "completed",
        outputSummary: "First step summary",
      }),
      makeStepRun({
        id: "s1",
        kind: "agent_prompt",
        status: "completed",
        outputSummary: "Second step summary",
      }),
      makeStepRun({
        id: "s2",
        kind: "checkpoint",
        status: "waiting",
      }),
    ],
  });
  assert.equal(getLatestCheckpointPreviewOutput(runWithPreview), "Second step summary");
});
