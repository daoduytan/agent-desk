import test from "node:test";
import assert from "node:assert/strict";
import { ApiRequestError, formatApiError } from "../src/api.ts";
import { parseRouteFromHash } from "../src/lib/subagents.ts";
import {
  WORKFLOW_STARTER_PRESETS,
  appendVariableToken,
  buildAttachedWorkflowRunInput,
  buildCheckpointDecisionPayload,
  buildStartWorkflowRunInput,
  buildWorkflowTemplateInput,
  canEditWorkflowRunSteps,
  canSubmitComposer,
  collectWorkflowTargetSessions,
  countActiveWorkflowRuns,
  createAttachedDraftFromTemplate,
  createCustomAttachedDraft,
  createExistingSessionAttachedDraft,
  filterWorkflowRuns,
  filterWorkflowTemplatesByQuery,
  filterWorkflowTemplatesForProject,
  formatAttachedWorkflowNumberedPreview,
  formatAttachedWorkflowPreviewSteps,
  formatWorkflowStepSummary,
  getActiveWorkflowForSession,
  getCheckpointRetryTargets,
  getEditableStepStartIndex,
  getLatestCheckpointPreviewOutput,
  getWorkflowRunDetailActions,
  hashForWorkflows,
  isActiveWorkflowRun,
  isSessionLockedByWorkflow,
  makeDefaultStepSpec,
  normalizeWorkspaceForCompare,
  parseWorkflowRouteFromHash,
  pickHandoffTargetSession,
  reconcileEditingRunTransition,
  resolveComposerSubmitMode,
  saveWorkflowRunEdit,
  shouldShowAttachCombineToggle,
  shouldShowComposerSendButton,
  syncEditingRunState,
  toWorkflowStepSpec,
  sanitizeStepsForTemplate,
  stripUploadAttachmentsFromSteps,
  validateAttachedWorkflowDraft,
  validateWorkflowSteps,
  workflowRunProgressLabel,
  workflowRunStatusLabel,
  workflowSessionModeLabel,
  type WorkflowAttachDraft,
} from "../src/lib/workflows.ts";
import type { ComposerAttachmentItem } from "../src/lib/attachments.ts";
import type {
  PromptAttachment,
  Session,
  WorkflowRun,
  WorkflowStepRun,
  WorkflowStepSpec,
  WorkflowTemplate,
} from "../src/types.ts";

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
    { index: 0, label: "Step 1: Analyze" },
    { index: 2, label: "Step 3: Subagent Session" },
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

  assert.equal(workflowRunStatusLabel("waiting_checkpoint"), "Waiting Approval");
  assert.equal(workflowSessionModeLabel("new_sub"), "Subagent Session");
  assert.equal(
    workflowRunProgressLabel({
      status: "running",
      waitingCurrentTurn: true,
      currentStepIndex: -1,
      steps: [makeStepRun(), makeStepRun()],
    }),
    "Waiting for current turn (2 steps)"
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

function makeSession(overrides: Partial<Session> = {}): Session {
  return {
    id: "sess-1",
    nodeId: "mac-mini-local",
    agentType: "antigravity",
    workspacePath: "/tmp/agent-desk",
    projectName: "agent-desk",
    title: "Implement feature",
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
    updatedAt: 1700000001000,
    ...overrides,
  };
}

function makeTemplate(overrides: Partial<WorkflowTemplate> = {}): WorkflowTemplate {
  return {
    id: "wft-1",
    name: "Review",
    autoApprove: false,
    steps: [
      {
        id: "wfs-old",
        title: "Review",
        kind: "agent_prompt",
        sessionMode: "continue",
        prompt: "Review the diff",
      },
    ],
    createdAt: 1700000000000,
    updatedAt: 1700000001000,
    ...overrides,
  };
}

test("createAttachedDraftFromTemplate picks combine mode and strips run-specific fields", () => {
  const appendTpl = makeTemplate({
    id: "wft-append",
    name: "Review Flow",
    steps: [
      {
        id: "wfs-run-1",
        title: "Review",
        kind: "agent_prompt",
        sessionMode: "existing",
        targetSessionId: "sess-stale",
        prompt: "Review recent changes",
        model: "sonnet",
      },
      {
        id: "wfs-run-2",
        title: "Approve",
        kind: "checkpoint",
      },
    ],
  });

  const appendDraft = createAttachedDraftFromTemplate(appendTpl);
  assert.equal(appendDraft.source, "template");
  assert.equal(appendDraft.templateId, "wft-append");
  assert.equal(appendDraft.templateName, "Review Flow");
  assert.equal(appendDraft.combineMode, "append");
  assert.equal(appendDraft.steps.length, 2);
  assert.equal(appendDraft.steps[0].id, undefined);
  assert.equal(appendDraft.steps[0].targetSessionId, undefined);
  assert.equal(appendDraft.steps[0].sessionMode, "continue");
  assert.equal(appendDraft.steps[0].model, "sonnet");
  assert.equal(appendDraft.steps[1].id, undefined);
  assert.equal(appendDraft.steps[1].kind, "checkpoint");

  const varsTpl = makeTemplate({
    id: "wft-vars",
    name: "Templated",
    steps: [
      {
        id: "wfs-var-1",
        title: "Implement",
        kind: "agent_prompt",
        sessionMode: "new",
        prompt: "Implement {{title}}:\n{{description}}",
      },
    ],
  });
  const varsDraft = createAttachedDraftFromTemplate(varsTpl);
  assert.equal(varsDraft.combineMode, "template_vars");
  assert.equal(varsDraft.steps[0].id, undefined);
  assert.equal(varsDraft.steps[0].sessionMode, "new");

  const customDraft = createCustomAttachedDraft();
  assert.equal(customDraft.source, "custom");
  assert.equal(customDraft.templateId, undefined);
  assert.equal(customDraft.combineMode, "append");
  assert.equal(customDraft.steps.length, 1);
  assert.equal(customDraft.steps[0].kind, "agent_prompt");
  assert.equal(customDraft.steps[0].sessionMode, "continue");

  const handoffDraft = createExistingSessionAttachedDraft(
    makeSession({ id: "sess-handoff", title: "Refactor auth" })
  );
  assert.equal(handoffDraft.source, "custom");
  assert.equal(handoffDraft.combineMode, "append");
  assert.equal(handoffDraft.steps[0].sessionMode, "existing");
  assert.equal(handoffDraft.steps[0].targetSessionId, "sess-handoff");
  assert.equal(handoffDraft.steps[0].title, "Handoff: Refactor auth");

  const untitledHandoff = createExistingSessionAttachedDraft(
    makeSession({ id: "sess-untitled", title: "   " })
  );
  assert.equal(untitledHandoff.steps[0].title, "Handoff: sess-untitled");

  const longTitleHandoff = createExistingSessionAttachedDraft(
    makeSession({ id: "sess-long", title: "T".repeat(80) })
  );
  assert.equal(Array.from(longTitleHandoff.steps[0].title ?? "").length, 60);
});

test("buildAttachedWorkflowRunInput prepends prompt as step 1 and truncates run name to 80", () => {
  const tpl = makeTemplate({
    id: "wft-review",
    name: "Review",
    steps: [
      { title: "Review", kind: "agent_prompt", sessionMode: "continue", prompt: "Review diff" },
      { title: "Report", kind: "agent_prompt", sessionMode: "new_sub", prompt: "Summarize" },
    ],
  });
  const draft = createAttachedDraftFromTemplate(tpl);
  const prompt = "\n  Fix login bug\nHandle expired sessions safely  ";

  const res = buildAttachedWorkflowRunInput({
    draft,
    prompt,
    workspacePath: "/tmp/proj-a",
    projectName: "proj-a",
    nodeId: "node-1",
    attachSessionId: "sess-attach",
    sessionTitle: "Login bug",
    defaultAgent: "antigravity",
  });
  assert.equal(res.error, undefined);
  assert.ok(res.input);
  assert.equal(res.input.steps?.length, 3);
  assert.equal(res.input.steps?.[0].title, "Fix login bug");
  assert.equal(res.input.steps?.[0].prompt, "Fix login bug\nHandle expired sessions safely");
  assert.equal(res.input.steps?.[0].sessionMode, "continue");
  assert.equal(res.input.steps?.[1].title, "Review");
  assert.equal(res.input.steps?.[2].title, "Report");
  assert.equal(res.input.steps?.[2].sessionMode, "new_sub");
  assert.equal(res.input.inputTitle, "Fix login bug");
  assert.equal(
    res.input.inputDescription,
    "Fix login bug\nHandle expired sessions safely"
  );
  assert.equal(res.input.name, "Review · Fix login bug");
  assert.equal(res.input.templateId, "wft-review");
  assert.equal(res.input.workspacePath, "/tmp/proj-a");
  assert.equal(res.input.projectName, "proj-a");
  assert.equal(res.input.attachSessionId, "sess-attach");

  const longTpl = makeTemplate({
    id: "wft-long",
    name: "T".repeat(40),
    steps: [{ title: "Review", kind: "agent_prompt", prompt: "Check it" }],
  });
  const longPrompt = `${"🚀".repeat(90)}\nsecond line`;
  const longRes = buildAttachedWorkflowRunInput({
    draft: createAttachedDraftFromTemplate(longTpl),
    prompt: longPrompt,
    workspacePath: "/tmp/proj-a",
  });
  assert.equal(longRes.error, undefined);
  assert.ok(longRes.input);
  assert.equal(Array.from(longRes.input.name ?? "").length, 80);
  assert.equal(Array.from(longRes.input.inputTitle ?? "").length, 80);
  assert.equal(Array.from(longRes.input.steps?.[0].title ?? "").length, 60);
});

test("buildAttachedWorkflowRunInput keeps steps for template_vars and supports empty prompt", () => {
  const varsTpl = makeTemplate({
    id: "wft-vars",
    name: "Templated",
    steps: [
      {
        title: "Implement",
        kind: "agent_prompt",
        sessionMode: "continue",
        prompt: "Implement {{title}}:\n{{description}}",
      },
      {
        title: "Review",
        kind: "agent_prompt",
        sessionMode: "new",
        prompt: "Review changes",
      },
    ],
  });
  const varsDraft = createAttachedDraftFromTemplate(varsTpl);
  const varsPrompt = "Auth fix\nHandle expired tokens";
  const varsRes = buildAttachedWorkflowRunInput({
    draft: varsDraft,
    prompt: varsPrompt,
    workspacePath: "/tmp/proj-a",
  });
  assert.equal(varsRes.error, undefined);
  assert.ok(varsRes.input);
  assert.equal(varsRes.input.steps?.length, 2);
  assert.equal(varsRes.input.steps?.[0].title, "Implement");
  assert.equal(varsRes.input.steps?.[0].prompt, "Implement {{title}}:\n{{description}}");
  assert.equal(varsRes.input.inputTitle, "Auth fix");
  assert.equal(varsRes.input.inputDescription, varsPrompt);
  assert.equal(varsRes.input.name, "Templated · Auth fix");
  assert.equal(varsRes.input.templateId, "wft-vars");

  const appendTpl = makeTemplate({
    id: "wft-empty-prompt",
    name: "Review",
    steps: [
      { title: "Review", kind: "agent_prompt", prompt: "Review code" },
      { title: "Report", kind: "agent_prompt", prompt: "Report findings" },
    ],
  });
  const emptyPromptRes = buildAttachedWorkflowRunInput({
    draft: createAttachedDraftFromTemplate(appendTpl),
    prompt: "   ",
    workspacePath: "/tmp/proj-a",
  });
  assert.equal(emptyPromptRes.error, undefined);
  assert.ok(emptyPromptRes.input);
  assert.equal(emptyPromptRes.input.name, "Review");
  assert.equal(emptyPromptRes.input.steps?.length, 2);
  assert.equal(emptyPromptRes.input.inputTitle, undefined);
  assert.equal(emptyPromptRes.input.inputDescription, undefined);
  assert.equal(emptyPromptRes.input.projectName, "proj-a");

  const customDraft = createCustomAttachedDraft();
  customDraft.steps[0].title = "Run tests";
  customDraft.steps[0].prompt = "Run cargo test";
  const customEmptyPrompt = buildAttachedWorkflowRunInput({
    draft: customDraft,
    prompt: "",
    workspacePath: "/tmp/proj-a",
  });
  assert.equal(customEmptyPrompt.error, undefined);
  assert.equal(customEmptyPrompt.input?.templateId, undefined);
  assert.equal(customEmptyPrompt.input?.name, "Run tests");

  const zeroStepPromptOnly = buildAttachedWorkflowRunInput({
    draft: { source: "custom", combineMode: "append", steps: [] },
    prompt: "Do it",
    workspacePath: "/tmp/proj-a",
  });
  assert.equal(zeroStepPromptOnly.error, undefined);
  assert.equal(zeroStepPromptOnly.input?.steps?.length, 1);
  assert.equal(zeroStepPromptOnly.input?.steps?.[0].title, "Do it");
  assert.equal(zeroStepPromptOnly.input?.name, "Do it");
});

test("buildAttachedWorkflowRunInput rejects empty agent prompt and existing step without target", () => {
  const blankStepDraft = createCustomAttachedDraft();
  assert.match(validateAttachedWorkflowDraft(blankStepDraft) ?? "", /prompt/i);
  const blankRes = buildAttachedWorkflowRunInput({
    draft: blankStepDraft,
    prompt: "",
    workspacePath: "/tmp/proj-a",
  });
  assert.match(blankRes.error ?? "", /prompt/i);

  const missingTargetDraft = createCustomAttachedDraft();
  missingTargetDraft.steps[0] = {
    kind: "agent_prompt",
    sessionMode: "existing",
    prompt: "Continue work",
    targetSessionId: "  ",
  };
  assert.match(validateAttachedWorkflowDraft(missingTargetDraft) ?? "", /phiên đích/i);
  const missingTargetRes = buildAttachedWorkflowRunInput({
    draft: missingTargetDraft,
    prompt: "",
    workspacePath: "/tmp/proj-a",
  });
  assert.match(missingTargetRes.error ?? "", /phiên đích/i);

  const zeroStepsEmptyPrompt = buildAttachedWorkflowRunInput({
    draft: { source: "custom", combineMode: "append", steps: [] },
    prompt: "",
    workspacePath: "/tmp/proj-a",
  });
  assert.match(zeroStepsEmptyPrompt.error ?? "", /ít nhất 1 bước/i);

  const missingWsRes = buildAttachedWorkflowRunInput({
    draft: createCustomAttachedDraft(),
    prompt: "Do it",
    workspacePath: "   ",
  });
  assert.match(missingWsRes.error ?? "", /workspace/i);

  const nulNameRes = buildAttachedWorkflowRunInput({
    draft: createAttachedDraftFromTemplate(
      makeTemplate({ name: "Bad\0Name", steps: [{ kind: "agent_prompt", prompt: "Plan" }] })
    ),
    prompt: "",
    workspacePath: "/tmp/proj-a",
  });
  assert.match(nulNameRes.error ?? "", /NUL/i);
});

test("buildAttachedWorkflowRunInput forces first step to new for new-session drafts", () => {
  const customDraft = createCustomAttachedDraft();
  customDraft.steps = [
    { title: "Plan", kind: "agent_prompt", sessionMode: "continue", prompt: "Plan it" },
    {
      title: "Continue",
      kind: "agent_prompt",
      sessionMode: "existing",
      targetSessionId: "sess-target",
      prompt: "Continue there",
      model: "opus",
    },
  ];

  const forcedNew = buildAttachedWorkflowRunInput({
    draft: customDraft,
    prompt: "",
    workspacePath: "/tmp/proj-a",
    firstStepSessionMode: "new",
  });
  assert.equal(forcedNew.error, undefined);
  assert.equal(forcedNew.input?.steps?.[0].sessionMode, "new");
  assert.equal(forcedNew.input?.steps?.[1].sessionMode, "existing");
  assert.equal(forcedNew.input?.steps?.[1].targetSessionId, "sess-target");
  assert.equal(forcedNew.input?.steps?.[1].model, undefined);

  // `new_sub` is preserved when caller only requests `new`.
  customDraft.steps[0].sessionMode = "new_sub";
  const preservedSub = buildAttachedWorkflowRunInput({
    draft: customDraft,
    prompt: "",
    workspacePath: "/tmp/proj-a",
    firstStepSessionMode: "new",
  });
  assert.equal(preservedSub.input?.steps?.[0].sessionMode, "new_sub");

  // `existing` on step 1 is never overwritten by `firstStepSessionMode: "new"`.
  const handoff = createExistingSessionAttachedDraft(
    makeSession({ id: "sess-target", title: "Target" })
  );
  handoff.steps[0].prompt = "Run there";
  const handoffRes = buildAttachedWorkflowRunInput({
    draft: handoff,
    prompt: "",
    workspacePath: "/tmp/proj-a",
    firstStepSessionMode: "new",
  });
  assert.equal(handoffRes.input?.steps?.[0].sessionMode, "existing");
  assert.equal(handoffRes.input?.steps?.[0].targetSessionId, "sess-target");

  // In `append` mode with non-empty prompt, the prepended step 1 receives `new`.
  const appendDraft = createAttachedDraftFromTemplate(
    makeTemplate({
      steps: [
        { title: "Plan", kind: "agent_prompt", sessionMode: "continue", prompt: "Plan it" },
        { title: "Ship", kind: "agent_prompt", sessionMode: "new_sub", prompt: "Ship it" },
      ],
    })
  );
  const appendNew = buildAttachedWorkflowRunInput({
    draft: appendDraft,
    prompt: "Fix it",
    workspacePath: "/tmp/proj-a",
    firstStepSessionMode: "new",
  });
  assert.equal(appendNew.input?.steps?.length, 3);
  assert.equal(appendNew.input?.steps?.[0].sessionMode, "new");
  assert.equal(appendNew.input?.steps?.[1].sessionMode, "continue");
  assert.equal(appendNew.input?.steps?.[2].sessionMode, "new_sub");
});

test("formatAttachedWorkflowPreviewSteps prepends Your request only for append", () => {
  const appendDraft = createAttachedDraftFromTemplate(
    makeTemplate({
      steps: [
        { title: "Review", kind: "agent_prompt", prompt: "Review it" },
        { title: "Report", kind: "agent_prompt", prompt: "Report it" },
      ],
    })
  );
  assert.deepEqual(formatAttachedWorkflowPreviewSteps(appendDraft, "Fix login bug"), [
    "Yêu cầu của bạn",
    "Step 1: Review",
    "Step 2: Report",
  ]);
  assert.deepEqual(formatAttachedWorkflowPreviewSteps(appendDraft, "   "), [
    "Step 1: Review",
    "Step 2: Report",
  ]);

  const varsDraft = createAttachedDraftFromTemplate(
    makeTemplate({
      steps: [
        { title: "Implement", kind: "agent_prompt", prompt: "Implement {{title}}" },
        { title: "Review", kind: "agent_prompt", prompt: "Review it" },
      ],
    })
  );
  assert.deepEqual(formatAttachedWorkflowPreviewSteps(varsDraft, "Auth fix"), [
    "Step 1: Implement",
    "Step 2: Review",
  ]);
});

test("collectWorkflowTargetSessions marks disabled reasons and sorts idle first", () => {
  const sessions: Session[] = [
    makeSession({
      id: "sess-opencode",
      agentType: "opencode",
      workspacePath: "/tmp/proj-a",
      updatedAt: 900,
    }),
    makeSession({
      id: "sess-multi",
      agentType: "antigravity",
      isMultiAgent: true,
      workspacePath: "/tmp/proj-a",
      updatedAt: 950,
    }),
    makeSession({
      id: "sess-no-ws",
      agentType: "antigravity",
      workspacePath: "   ",
      updatedAt: 990,
    }),
    makeSession({
      id: "sess-wf",
      workspacePath: "/tmp/proj-a",
      status: "running",
      updatedAt: 800,
    }),
    makeSession({
      id: "sess-ext-run",
      workspacePath: "/tmp/proj-a",
      status: "running",
      updatedAt: 700,
    }),
    makeSession({
      id: "sess-idle-old",
      workspacePath: "/tmp/proj-a",
      status: "idle",
      updatedAt: 100,
    }),
    makeSession({
      id: "sess-idle-new",
      workspacePath: "/tmp/proj-a/",
      status: "idle",
      updatedAt: 500,
    }),
    makeSession({
      id: "sess-other-ws",
      workspacePath: "/tmp/proj-b",
      status: "idle",
      updatedAt: 1000,
    }),
  ];

  const activeRun = makeRun({
    id: "wfr-active",
    status: "waiting_checkpoint",
    currentSessionId: "sess-wf",
    sessionIds: ["sess-wf"],
  });

  const targets = collectWorkflowTargetSessions(sessions, [activeRun], {
    workspacePath: "/tmp/proj-a",
  });

  assert.deepEqual(
    targets.map((t) => t.session.id),
    ["sess-idle-new", "sess-idle-old", "sess-wf", "sess-ext-run", "sess-other-ws"]
  );

  const byId = new Map(targets.map((t) => [t.session.id, t]));
  assert.equal(byId.get("sess-idle-new")?.inWorkflow, false);
  assert.equal(byId.get("sess-idle-new")?.externalRunning, false);
  assert.equal(byId.get("sess-idle-new")?.localRunning, false);
  assert.equal(byId.get("sess-idle-new")?.disabledReason, null);
  assert.equal(byId.get("sess-idle-new")?.statusHint, "Sẵn sàng");

  assert.equal(byId.get("sess-wf")?.inWorkflow, true);
  assert.equal(byId.get("sess-wf")?.externalRunning, false);
  assert.equal(byId.get("sess-wf")?.disabledReason, "Đang gắn workflow khác");
  assert.equal(byId.get("sess-wf")?.statusHint, "Đang trong workflow");

  assert.equal(byId.get("sess-ext-run")?.inWorkflow, false);
  assert.equal(byId.get("sess-ext-run")?.externalRunning, true);
  assert.equal(byId.get("sess-ext-run")?.localRunning, false);
  assert.equal(byId.get("sess-ext-run")?.disabledReason, "Đang chạy ở IDE ngoài");
  assert.equal(byId.get("sess-ext-run")?.statusHint, "Đang chạy IDE ngoài");
  for (const item of targets) {
    assert.equal(
      item.localRunning && item.externalRunning,
      false,
      `Contradictory running flags for ${item.session.id}`
    );
  }

  // When streamingTurns distinguishes a local active turn, it stays selectable.
  const targetsWithLocal = collectWorkflowTargetSessions(sessions, [activeRun], {
    workspacePath: "/tmp/proj-a",
    streamingTurns: {
      "sess-ext-run": {
        sessionId: "sess-ext-run",
        userPrompt: "Running",
        assistantText: "",
        thoughtText: "",
        startedAt: 1,
      },
    },
  });
  const localItem = targetsWithLocal.find((t) => t.session.id === "sess-ext-run");
  assert.equal(localItem?.localRunning, true);
  assert.equal(localItem?.externalRunning, false);
  assert.equal(localItem?.disabledReason, null);
  assert.equal(localItem?.statusHint, "Đang chạy (sẽ đợi xong)");
});

test("canEditWorkflowRunSteps allows running, paused, waiting_checkpoint and failed only", () => {
  assert.equal(canEditWorkflowRunSteps(makeRun({ status: "running" })), true);
  assert.equal(canEditWorkflowRunSteps(makeRun({ status: "paused" })), true);
  assert.equal(canEditWorkflowRunSteps(makeRun({ status: "waiting_checkpoint" })), true);
  assert.equal(canEditWorkflowRunSteps(makeRun({ status: "failed" })), true);

  assert.equal(canEditWorkflowRunSteps(makeRun({ status: "completed" })), false);
  assert.equal(canEditWorkflowRunSteps(makeRun({ status: "cancelled" })), false);
  assert.equal(canEditWorkflowRunSteps(null), false);
  assert.equal(canEditWorkflowRunSteps(undefined), false);

  // Guard: getWorkflowRunDetailActions must remain untouched for running/waiting_checkpoint.
  assert.equal(getWorkflowRunDetailActions(makeRun({ status: "running" })), null);
  assert.equal(getWorkflowRunDetailActions(makeRun({ status: "waiting_checkpoint" })), null);
});

test("getEditableStepStartIndex covers waiting turn, pending, running and finished", () => {
  const twoSteps = [
    makeStepRun({ id: "s0", status: "completed" }),
    makeStepRun({ id: "s1", status: "pending" }),
  ];

  assert.equal(
    getEditableStepStartIndex(
      makeRun({ waitingCurrentTurn: true, currentStepIndex: 1, steps: twoSteps })
    ),
    0
  );
  assert.equal(
    getEditableStepStartIndex(
      makeRun({ waitingCurrentTurn: false, currentStepIndex: -1, steps: twoSteps })
    ),
    0
  );
  assert.equal(
    getEditableStepStartIndex(
      makeRun({ waitingCurrentTurn: false, currentStepIndex: 1, steps: twoSteps })
    ),
    1
  );
  assert.equal(
    getEditableStepStartIndex(
      makeRun({
        waitingCurrentTurn: false,
        currentStepIndex: 1,
        steps: [
          makeStepRun({ id: "s0", status: "completed" }),
          makeStepRun({ id: "s1", status: "failed" }),
        ],
      })
    ),
    1
  );
  assert.equal(
    getEditableStepStartIndex(
      makeRun({
        waitingCurrentTurn: false,
        waitingTargetSessionId: "sess-target",
        currentStepIndex: 1,
        steps: [
          makeStepRun({ id: "s0", status: "completed" }),
          makeStepRun({ id: "s1", status: "waiting" }),
        ],
      })
    ),
    1
  );
  // Checkpoint waiting without target session locks the checkpoint step itself.
  assert.equal(
    getEditableStepStartIndex(
      makeRun({
        waitingCurrentTurn: false,
        waitingTargetSessionId: "",
        currentStepIndex: 1,
        steps: [
          makeStepRun({ id: "s0", status: "completed" }),
          makeStepRun({ id: "s1", kind: "checkpoint", status: "waiting" }),
          makeStepRun({ id: "s2", status: "pending" }),
        ],
      })
    ),
    2
  );
  assert.equal(
    getEditableStepStartIndex(
      makeRun({
        waitingCurrentTurn: false,
        currentStepIndex: 0,
        steps: [
          makeStepRun({ id: "s0", status: "running" }),
          makeStepRun({ id: "s1", status: "pending" }),
        ],
      })
    ),
    1
  );
  assert.equal(
    getEditableStepStartIndex(
      makeRun({
        status: "completed",
        waitingCurrentTurn: false,
        currentStepIndex: 2,
        steps: twoSteps,
      })
    ),
    2
  );
});

test("SessionDetail composer allows empty prompt when a chain draft is attached", () => {
  const customDraft = createCustomAttachedDraft();
  assert.equal(
    canSubmitComposer({ prompt: "", attachDraft: null, sending: false }),
    false
  );
  assert.equal(
    canSubmitComposer({ prompt: "   \n  ", attachDraft: null, sending: false }),
    false
  );
  assert.equal(
    canSubmitComposer({ prompt: "Run tests", attachDraft: null, sending: false }),
    true
  );
  assert.equal(
    canSubmitComposer({ prompt: "", attachDraft: customDraft, sending: false }),
    true
  );
  assert.equal(
    canSubmitComposer({ prompt: "   ", attachDraft: customDraft, sending: false }),
    true
  );
  assert.equal(
    canSubmitComposer({ prompt: "Run tests", attachDraft: customDraft, sending: true }),
    false
  );
  assert.equal(
    canSubmitComposer({ prompt: "", attachDraft: customDraft, sending: true }),
    false
  );
});

test("startWorkflowRun input from SessionDetail attach draft carries attachSessionId", () => {
  const handoffDraft = createExistingSessionAttachedDraft(
    makeSession({ id: "sess-target", title: "Review Session" })
  );
  handoffDraft.steps[0].prompt = "Review the recent auth refactor";

  const emptyPromptRes = buildAttachedWorkflowRunInput({
    draft: handoffDraft,
    prompt: "   ",
    workspacePath: "/tmp/proj-a",
    projectName: "proj-a",
    nodeId: "mac-mini-local",
    attachSessionId: "sess-current",
  });
  assert.equal(emptyPromptRes.error, undefined);
  assert.ok(emptyPromptRes.input);
  assert.equal(emptyPromptRes.input.attachSessionId, "sess-current");
  assert.equal(emptyPromptRes.input.nodeId, "mac-mini-local");
  assert.equal(emptyPromptRes.input.workspacePath, "/tmp/proj-a");
  assert.equal(emptyPromptRes.input.projectName, "proj-a");
  assert.equal(emptyPromptRes.input.inputTitle, undefined);
  assert.equal(emptyPromptRes.input.inputDescription, undefined);
  assert.equal(emptyPromptRes.input.steps?.length, 1);
  assert.equal(emptyPromptRes.input.steps?.[0].sessionMode, "existing");
  assert.equal(emptyPromptRes.input.steps?.[0].targetSessionId, "sess-target");

  const tplDraft = createAttachedDraftFromTemplate(
    makeTemplate({
      id: "wft-follow",
      name: "Follow-up",
      steps: [
        { title: "Verify", kind: "agent_prompt", sessionMode: "continue", prompt: "Verify tests" },
      ],
    })
  );
  const withPromptRes = buildAttachedWorkflowRunInput({
    draft: tplDraft,
    prompt: "Fix bug #42",
    workspacePath: "/tmp/proj-a",
    projectName: "proj-a",
    nodeId: "mac-mini-local",
    attachSessionId: "sess-current",
  });
  assert.equal(withPromptRes.error, undefined);
  assert.equal(withPromptRes.input?.attachSessionId, "sess-current");
  assert.equal(withPromptRes.input?.steps?.length, 2);
  assert.equal(withPromptRes.input?.steps?.[0].prompt, "Fix bug #42");
  assert.equal(withPromptRes.input?.steps?.[1].title, "Verify");
});

test("handoff target excludes currentSession even when newest idle and returns null when none else eligible", () => {
  const current = makeSession({
    id: "sess-current",
    title: "Current Session",
    workspacePath: "/tmp/proj-a",
    status: "idle",
    updatedAt: 9999,
  });
  const otherIdle = makeSession({
    id: "sess-other",
    title: "Other Session",
    workspacePath: "/tmp/proj-a",
    status: "idle",
    updatedAt: 500,
  });
  const externalRunning = makeSession({
    id: "sess-busy",
    title: "Busy IDE Session",
    workspacePath: "/tmp/proj-a",
    status: "running",
    updatedAt: 8000,
  });

  // Even without excludeSessionId, pickHandoffTargetSession must skip currentSession.id
  const unfilteredTargets = collectWorkflowTargetSessions(
    [current, externalRunning, otherIdle],
    [],
    { workspacePath: "/tmp/proj-a" }
  );
  assert.equal(unfilteredTargets[0]?.session.id, "sess-current");
  const picked = pickHandoffTargetSession(unfilteredTargets, "sess-current");
  assert.equal(picked?.session.id, "sess-other");

  // With excludeSessionId, currentSession is also excluded from target dropdown options
  const filteredTargets = collectWorkflowTargetSessions(
    [current, externalRunning, otherIdle],
    [],
    { workspacePath: "/tmp/proj-a", excludeSessionId: "sess-current" }
  );
  assert.deepEqual(
    filteredTargets.map((t) => t.session.id),
    ["sess-other", "sess-busy"]
  );
  assert.equal(
    pickHandoffTargetSession(filteredTargets, "sess-current")?.session.id,
    "sess-other"
  );

  // When currentSession is the only eligible session, returns null
  const onlyCurrent = collectWorkflowTargetSessions([current, externalRunning], [], {
    workspacePath: "/tmp/proj-a",
  });
  assert.equal(pickHandoffTargetSession(onlyCurrent, "sess-current"), null);

  const onlyCurrentExcluded = collectWorkflowTargetSessions(
    [current, externalRunning],
    [],
    { workspacePath: "/tmp/proj-a", excludeSessionId: "sess-current" }
  );
  assert.equal(
    pickHandoffTargetSession(onlyCurrentExcluded, "sess-current"),
    null
  );
});

test("saveWorkflowRunEdit saves steps before project and skips project when workspace unchanged", async () => {
  const order: string[] = [];
  const afterSteps = makeRun({ id: "wfr-edit", workspacePath: "/tmp/old" });
  const afterProject = makeRun({ id: "wfr-edit", workspacePath: "/tmp/new" });

  const changedResult = await saveWorkflowRunEdit({
    workspaceChanged: true,
    updateSteps: async () => {
      order.push("steps:start");
      await Promise.resolve();
      order.push("steps:end");
      return afterSteps;
    },
    updateProject: async () => {
      order.push("project");
      return afterProject;
    },
  });
  assert.deepEqual(order, ["steps:start", "steps:end", "project"]);
  assert.equal(changedResult, afterProject);

  const unchangedOrder: string[] = [];
  let projectCalls = 0;
  const unchangedResult = await saveWorkflowRunEdit({
    workspaceChanged: false,
    updateSteps: async () => {
      unchangedOrder.push("steps");
      return afterSteps;
    },
    updateProject: async () => {
      projectCalls += 1;
      return afterProject;
    },
  });
  assert.deepEqual(unchangedOrder, ["steps"]);
  assert.equal(projectCalls, 0);
  assert.equal(unchangedResult, afterSteps);
});

test("saveWorkflowRunEdit stops before project when steps update fails", async () => {
  let projectCalls = 0;
  await assert.rejects(
    () =>
      saveWorkflowRunEdit({
        workspaceChanged: true,
        updateSteps: async () => {
          throw new ApiRequestError(409, "conflict", "invalid_step_edit");
        },
        updateProject: async () => {
          projectCalls += 1;
          return makeRun();
        },
      }),
    (err: unknown) => err instanceof ApiRequestError && err.code === "invalid_step_edit"
  );
  assert.equal(projectCalls, 0);
});

test("normalizeWorkspaceForCompare, validateWorkflowSteps(allowEmpty), and syncEditingRunState handle run tail edits", () => {
  assert.equal(normalizeWorkspaceForCompare("  /tmp/repo///  "), "/tmp/repo");
  assert.equal(normalizeWorkspaceForCompare("  /// "), "/");
  assert.equal(normalizeWorkspaceForCompare("/tmp/Repo"), "/tmp/Repo");

  assert.match(validateWorkflowSteps([], false) ?? "", /ít nhất 1 bước/i);
  assert.equal(validateWorkflowSteps([], false, true), null);

  const locked0 = toWorkflowStepSpec(
    makeStepRun({ id: "s0", title: "Analyze", status: "completed", outputSummary: "done" })
  );
  assert.deepEqual(locked0, {
    id: "s0",
    title: "Analyze",
    kind: "agent_prompt",
    sessionMode: "continue",
    prompt: "Do work",
    model: "",
  });

  // While running advances s1 -> running, s1 moves into locked prefix and is pruned from editingSteps,
  // while newly added draft steps (no id) remain intact.
  const updatedRun = makeRun({
    status: "running",
    currentStepIndex: 1,
    steps: [
      makeStepRun({ id: "s0", title: "Analyze", status: "completed" }),
      makeStepRun({ id: "s1", title: "Implement", status: "running" }),
      makeStepRun({ id: "s2", title: "Verify", status: "pending" }),
    ],
  });
  const synced = syncEditingRunState({
    updatedRun,
    prevLockedSteps: [locked0],
    prevEditingSteps: [
      { id: "s1", title: "Implement", kind: "agent_prompt", prompt: "Do" },
      { id: "", title: "New tail", kind: "checkpoint" },
      { id: "s2", title: "Verify", kind: "agent_prompt", prompt: "Test" },
    ],
  });
  assert.equal(synced.closeEditor, false);
  assert.equal(synced.lockedChanged, true);
  assert.equal(synced.pruned, true);
  assert.deepEqual(
    synced.lockedSteps.map((s) => s.id),
    ["s0", "s1"]
  );
  assert.deepEqual(
    synced.editingSteps.map((s) => s.title),
    ["New tail", "Verify"]
  );

  // If pruning empties all remaining tail steps (hadSteps && pruned && nextTail.length === 0), close editor.
  const allLockedRun = makeRun({
    status: "running",
    currentStepIndex: 1,
    steps: [
      makeStepRun({ id: "s0", status: "completed" }),
      makeStepRun({ id: "s1", status: "running" }),
    ],
  });
  const emptied = syncEditingRunState({
    updatedRun: allLockedRun,
    prevLockedSteps: [locked0],
    prevEditingSteps: [{ id: "s1", title: "Last", kind: "agent_prompt", prompt: "Do" }],
  });
  assert.equal(emptied.closeEditor, true);

  // Terminal run closes editor.
  const completed = syncEditingRunState({
    updatedRun: makeRun({ status: "completed" }),
    prevLockedSteps: [locked0],
    prevEditingSteps: [],
  });
  assert.equal(completed.closeEditor, true);
});

test("syncEditingRunState prepends unlocked step when running step fails and shrinks lockedSteps", () => {
  const locked0 = toWorkflowStepSpec(
    makeStepRun({ id: "s0", title: "Analyze", status: "completed" })
  );
  const locked1 = toWorkflowStepSpec(
    makeStepRun({
      id: "s1",
      title: "Implement",
      status: "running",
      prompt: "Implement feature",
    })
  );

  // s1 transitions running -> failed, shrinking getEditableStepStartIndex from 2 to 1.
  const failedRun = makeRun({
    status: "failed",
    currentStepIndex: 1,
    steps: [
      makeStepRun({ id: "s0", title: "Analyze", status: "completed" }),
      makeStepRun({
        id: "s1",
        title: "Implement",
        status: "failed",
        prompt: "Implement feature",
      }),
      makeStepRun({ id: "s2", title: "Verify", status: "pending", prompt: "Verify" }),
    ],
  });

  // Case 1: existing tail step (with user edits) + newly added id-less draft step are preserved,
  // unlocked s1 is prepended without duplicating s2.
  const synced = syncEditingRunState({
    updatedRun: failedRun,
    prevLockedSteps: [locked0, locked1],
    prevEditingSteps: [
      { id: "s2", title: "Verify (edited)", kind: "agent_prompt", prompt: "Edited verify" },
      { id: "", title: "New draft step", kind: "checkpoint" },
    ],
  });

  assert.equal(synced.closeEditor, false);
  assert.equal(synced.lockedChanged, true);
  assert.equal(synced.pruned, false);
  assert.equal(synced.tailChanged, true);
  assert.equal(synced.prependedCount, 1);
  assert.deepEqual(
    synced.lockedSteps.map((s) => s.id),
    ["s0"]
  );
  assert.deepEqual(
    synced.editingSteps.map((s) => ({ id: s.id ?? "", title: s.title })),
    [
      { id: "s1", title: "Implement" },
      { id: "s2", title: "Verify (edited)" },
      { id: "", title: "New draft step" },
    ]
  );

  // Case 2: user had emptied the editable tail while s1 was locked; when s1 fails, s1 becomes editable.
  const runWithoutTail = makeRun({
    status: "failed",
    currentStepIndex: 1,
    steps: [
      makeStepRun({ id: "s0", title: "Analyze", status: "completed" }),
      makeStepRun({ id: "s1", title: "Implement", status: "failed" }),
    ],
  });
  const syncedEmptyTail = syncEditingRunState({
    updatedRun: runWithoutTail,
    prevLockedSteps: [locked0, locked1],
    prevEditingSteps: [],
  });
  assert.equal(syncedEmptyTail.closeEditor, false);
  assert.equal(syncedEmptyTail.tailChanged, true);
  assert.equal(syncedEmptyTail.prependedCount, 1);
  assert.deepEqual(
    syncedEmptyTail.editingSteps.map((s) => s.id),
    ["s1"]
  );
});

test("shouldShowComposerSendButton shows Send for running session when attachDraft is active", () => {
  // Running without attach -> only Stop button.
  assert.equal(
    shouldShowComposerSendButton({
      isRunning: true,
      hasAttachDraft: false,
      hasActiveWorkflow: false,
      canSendPrompt: true,
      workflowLocked: false,
    }),
    false
  );

  // Running with attachDraft and no active workflow -> Send button shown alongside Stop.
  assert.equal(
    shouldShowComposerSendButton({
      isRunning: true,
      hasAttachDraft: true,
      hasActiveWorkflow: false,
      canSendPrompt: true,
      workflowLocked: false,
    }),
    true
  );

  // Running with attachDraft is blocked if session already has an active workflow or is locked.
  assert.equal(
    shouldShowComposerSendButton({
      isRunning: true,
      hasAttachDraft: true,
      hasActiveWorkflow: true,
      canSendPrompt: true,
      workflowLocked: false,
    }),
    false
  );
  assert.equal(
    shouldShowComposerSendButton({
      isRunning: true,
      hasAttachDraft: true,
      hasActiveWorkflow: false,
      canSendPrompt: true,
      workflowLocked: true,
    }),
    false
  );
  assert.equal(
    shouldShowComposerSendButton({
      isRunning: true,
      hasAttachDraft: true,
      hasActiveWorkflow: false,
      canSendPrompt: false,
      workflowLocked: false,
    }),
    false
  );

  // Idle session allows normal prompt send.
  assert.equal(
    shouldShowComposerSendButton({
      isRunning: false,
      hasAttachDraft: false,
      hasActiveWorkflow: false,
      canSendPrompt: true,
      workflowLocked: false,
    }),
    true
  );
});

test("resolveComposerSubmitMode guards attachDraft against concurrent activeWorkflow before falling back to prompt", () => {
  const customDraft = createCustomAttachedDraft();
  assert.equal(
    resolveComposerSubmitMode({ attachDraft: customDraft, hasActiveWorkflow: true }),
    "attach_conflict"
  );
  assert.equal(
    resolveComposerSubmitMode({ attachDraft: customDraft, hasActiveWorkflow: false }),
    "attach"
  );
  assert.equal(
    resolveComposerSubmitMode({ attachDraft: null, hasActiveWorkflow: true }),
    "prompt"
  );
  assert.equal(
    resolveComposerSubmitMode({ attachDraft: null, hasActiveWorkflow: false }),
    "prompt"
  );
});

test("reconcileEditingRunTransition promotes step-2 editError to actionError when editor auto-closes", () => {
  const step0 = makeStepRun({ id: "s0", title: "Analyze", status: "completed" });
  const step1 = makeStepRun({ id: "s1", title: "Review", status: "pending" });
  const locked0 = toWorkflowStepSpec(step0);
  const tail1 = toWorkflowStepSpec(step1);

  // Run becomes terminal while Step 2 project error is pending -> promotes error before close.
  const completedRes = reconcileEditingRunTransition({
    updatedRun: makeRun({
      status: "completed",
      currentStepIndex: 2,
      steps: [
        { ...step0, status: "completed" },
        { ...step1, status: "completed" },
      ],
    }),
    prevLockedSteps: [locked0],
    prevEditingSteps: [tail1],
    editError: "Đã lưu các bước nhưng không thể cập nhật dự án thực thi.",
  });
  assert.equal(completedRes.closeEditor, true);
  assert.equal(
    completedRes.promotedActionError,
    "Đã lưu các bước nhưng không thể cập nhật dự án thực thi."
  );

  // Remaining tail gets locked -> closes editor and promotes error.
  const allLockedRes = reconcileEditingRunTransition({
    updatedRun: makeRun({
      status: "running",
      currentStepIndex: 1,
      steps: [
        { ...step0, status: "completed" },
        { ...step1, status: "running" },
      ],
    }),
    prevLockedSteps: [locked0],
    prevEditingSteps: [tail1],
    editError: "Không thể cập nhật dự án.",
  });
  assert.equal(allLockedRes.closeEditor, true);
  assert.equal(allLockedRes.promotedActionError, "Không thể cập nhật dự án.");

  // Editor stays open -> error remains inline in editor, not promoted.
  const openRes = reconcileEditingRunTransition({
    updatedRun: makeRun({
      status: "running",
      currentStepIndex: 1,
      steps: [step0, step1],
    }),
    prevLockedSteps: [locked0],
    prevEditingSteps: [tail1],
    editError: "Validation error",
  });
  assert.equal(openRes.closeEditor, false);
  assert.equal(openRes.promotedActionError, null);
});

// ---------------------------------------------------------------------------
// Stage 2E-2: workflow step attachments & composer/workflow merge
// ---------------------------------------------------------------------------

function makePromptAttachment(
  overrides: Partial<PromptAttachment> = {}
): PromptAttachment {
  return {
    id: "",
    kind: "workspace",
    name: "file.txt",
    relPath: "src/file.txt",
    mimeType: "text/plain",
    sizeBytes: 12,
    isImage: false,
    ...overrides,
  };
}

function makeUploadAttachment(id: string): PromptAttachment {
  return makePromptAttachment({
    id,
    kind: "upload",
    name: `${id}.png`,
    relPath: "",
    mimeType: "image/png",
    sizeBytes: 2048,
    isImage: true,
  });
}

function makeReadyAttachmentItem(
  attachment: PromptAttachment,
  clientId = `att-${attachment.id || attachment.relPath}`
): ComposerAttachmentItem {
  return {
    clientId,
    status: "ready",
    attachment,
    name: attachment.name,
    isImage: Boolean(attachment.isImage),
    sizeBytes: attachment.sizeBytes,
  };
}

test("canSubmitComposer allows composer attachments together with attachDraft", () => {
  const draft = createCustomAttachedDraft();
  draft.steps[0].prompt = "Review the diff";
  const readyUpload = makeReadyAttachmentItem(makeUploadAttachment("att-1"));
  const readyWorkspace = makeReadyAttachmentItem(
    makePromptAttachment({ relPath: "docs/spec.md", name: "spec.md" }),
    "att-ws"
  );

  // Empty prompt + attachDraft + ready attachments -> allowed (2E-2 lifted mutual exclusion).
  assert.equal(
    canSubmitComposer({
      prompt: "",
      attachDraft: draft,
      sending: false,
      attachments: [readyUpload],
    }),
    true
  );
  assert.equal(
    canSubmitComposer({
      prompt: "   ",
      attachDraft: draft,
      sending: false,
      attachments: [readyUpload, readyWorkspace],
    }),
    true
  );
  // Attachments alone (no draft, no text) still submit.
  assert.equal(
    canSubmitComposer({
      prompt: "",
      attachDraft: null,
      sending: false,
      attachments: [readyUpload],
    }),
    true
  );
  // Uploading/error chips still block submission.
  const uploadingItem: ComposerAttachmentItem = {
    clientId: "att-up",
    status: "uploading",
    name: "pending.png",
    isImage: true,
  };
  assert.equal(
    canSubmitComposer({
      prompt: "hi",
      attachDraft: draft,
      sending: false,
      attachments: [readyUpload, uploadingItem],
    }),
    false
  );
  const errorItem: ComposerAttachmentItem = {
    clientId: "att-err",
    status: "error",
    name: "bad.png",
    isImage: true,
    errorMessage: "boom",
  };
  assert.equal(
    canSubmitComposer({
      prompt: "hi",
      attachDraft: null,
      sending: false,
      attachments: [errorItem],
    }),
    false
  );
});

test("buildAttachedWorkflowRunInput append mode merges composer attachments into step 0", () => {
  const draft: WorkflowAttachDraft = {
    source: "custom",
    combineMode: "append",
    steps: [
      { kind: "agent_prompt", sessionMode: "continue", prompt: "Review code" },
    ],
  };
  const upload = makeUploadAttachment("att-up-1");
  const ws = makePromptAttachment({ relPath: "docs/a.md", name: "a.md" });

  // Attachment-only submit (empty prompt) still creates step 0.
  const res = buildAttachedWorkflowRunInput({
    draft,
    prompt: "   ",
    workspacePath: "/tmp/proj-a",
    attachments: [upload, ws],
  });
  assert.equal(res.error, undefined);
  assert.ok(res.input);
  assert.equal(res.input.steps?.length, 2);
  const step0 = res.input.steps?.[0];
  assert.equal(step0?.kind, "agent_prompt");
  assert.equal(step0?.prompt, "");
  assert.equal(step0?.sessionMode, "continue");
  assert.deepEqual(step0?.attachments, [upload, ws]);

  // firstStepSessionMode still applies to the prepended step.
  const resNew = buildAttachedWorkflowRunInput({
    draft,
    prompt: "",
    workspacePath: "/tmp/proj-a",
    firstStepSessionMode: "new",
    attachments: [upload],
  });
  assert.equal(resNew.input?.steps?.[0].sessionMode, "new");
  assert.equal(resNew.input?.steps?.[0].attachments?.length, 1);

  // No attachments + empty prompt + append keeps old behaviour (no step 0).
  const resNoAtt = buildAttachedWorkflowRunInput({
    draft,
    prompt: "",
    workspacePath: "/tmp/proj-a",
  });
  assert.equal(resNoAtt.input?.steps?.length, 1);
  assert.equal(resNoAtt.input?.steps?.[0].prompt, "Review code");
});

test("buildAttachedWorkflowRunInput template_vars merges composer attachments into first agent_prompt", () => {
  const stepWs = makePromptAttachment({
    relPath: "docs/existing.md",
    name: "existing.md",
  });
  const tpl = makeTemplate({
    id: "wft-att",
    name: "Attach Flow",
    steps: [
      {
        title: "Implement",
        kind: "agent_prompt",
        sessionMode: "continue",
        prompt: "Implement {{title}}",
        attachments: [stepWs],
      },
      { title: "Gate", kind: "checkpoint" },
    ],
  });
  const draft = createAttachedDraftFromTemplate(tpl);
  assert.equal(draft.combineMode, "template_vars");

  const upload1 = makeUploadAttachment("att-1");
  const upload2 = makeUploadAttachment("att-2");
  // Duplicate of the step's workspace attachment must dedupe away.
  const wsDup = makePromptAttachment({
    relPath: "docs/existing.md",
    name: "existing.md",
  });

  const res = buildAttachedWorkflowRunInput({
    draft,
    prompt: "Auth fix",
    workspacePath: "/tmp/proj-a",
    attachments: [upload1, wsDup, upload2],
  });
  assert.equal(res.error, undefined);
  assert.ok(res.input);
  assert.equal(res.input.steps?.length, 2);
  assert.deepEqual(res.input.steps?.[0].attachments, [
    stepWs,
    upload1,
    upload2,
  ]);
  // Checkpoint step never receives attachments.
  assert.equal(res.input.steps?.[1].attachments, undefined);

  // Merged step exceeding MAX_PROMPT_ATTACHMENTS (10) is rejected.
  const manyTpl = makeTemplate({
    steps: [
      {
        kind: "agent_prompt",
        sessionMode: "continue",
        prompt: "Do {{title}}",
        attachments: Array.from({ length: 9 }, (_, i) =>
          makeUploadAttachment(`tpl-${i}`)
        ),
      },
    ],
  });
  const manyRes = buildAttachedWorkflowRunInput({
    draft: createAttachedDraftFromTemplate(manyTpl),
    prompt: "x",
    workspacePath: "/tmp/proj-a",
    attachments: [makeUploadAttachment("extra-1"), makeUploadAttachment("extra-2")],
  });
  assert.match(manyRes.error ?? "", /10|tệp|attachment/i);

  // template_vars draft without any agent_prompt step cannot absorb attachments.
  const noAgentDraft: WorkflowAttachDraft = {
    source: "custom",
    combineMode: "template_vars",
    steps: [{ title: "Gate", kind: "checkpoint" }],
  };
  const noAgentRes = buildAttachedWorkflowRunInput({
    draft: noAgentDraft,
    prompt: "x",
    workspacePath: "/tmp/proj-a",
    attachments: [upload1],
  });
  assert.match(noAgentRes.error ?? "", /agent|bước|prompt/i);
});

test("validateWorkflowSteps enforces attachment rules for agent_prompt steps", () => {
  const upload = makeUploadAttachment("att-1");
  const ws = makePromptAttachment({ relPath: "src/a.ts", name: "a.ts" });

  // Attachment-only agent_prompt step is valid (prompt may be empty).
  assert.equal(
    validateWorkflowSteps(
      [{ kind: "agent_prompt", sessionMode: "continue", prompt: "", attachments: [upload, ws] }],
      false
    ),
    null
  );
  // Still invalid when both prompt and attachments are empty.
  assert.match(
    validateWorkflowSteps(
      [{ kind: "agent_prompt", sessionMode: "continue", prompt: "  " }],
      false
    ) ?? "",
    /prompt/i
  );

  // Non-agent_prompt steps reject attachments.
  assert.match(
    validateWorkflowSteps(
      [{ kind: "checkpoint", attachments: [ws] }],
      false
    ) ?? "",
    /agent_prompt|chỉ|step/i
  );
  assert.match(
    validateWorkflowSteps(
      [{ kind: "update_task_status", targetStatus: "review", attachments: [ws] }],
      false
    ) ?? "",
    /agent_prompt|chỉ|step/i
  );

  // Max 10 attachments per step.
  const eleven = Array.from({ length: 11 }, (_, i) =>
    makeUploadAttachment(`att-${i}`)
  );
  assert.match(
    validateWorkflowSteps(
      [{ kind: "agent_prompt", sessionMode: "continue", prompt: "go", attachments: eleven }],
      false
    ) ?? "",
    /10|tệp|attachment/i
  );
  const ten = eleven.slice(0, 10);
  assert.equal(
    validateWorkflowSteps(
      [{ kind: "agent_prompt", sessionMode: "continue", prompt: "go", attachments: ten }],
      false
    ),
    null
  );

  // Templates reject upload attachments but keep workspace ones.
  assert.match(
    validateWorkflowSteps(
      [{ kind: "agent_prompt", sessionMode: "continue", prompt: "go", attachments: [upload] }],
      true
    ) ?? "",
    /template|upload|tệp/i
  );
  assert.equal(
    validateWorkflowSteps(
      [{ kind: "agent_prompt", sessionMode: "continue", prompt: "go", attachments: [ws] }],
      true
    ),
    null
  );

  // Workspace path validation: absolute and traversal rejected.
  for (const badPath of ["/etc/passwd", "../secret.txt", "a/../../b.txt", ""]) {
    assert.match(
      validateWorkflowSteps(
        [
          {
            kind: "agent_prompt",
            sessionMode: "continue",
            prompt: "go",
            attachments: [makePromptAttachment({ relPath: badPath, name: "x" })],
          },
        ],
        false
      ) ?? "",
      /relPath|path|đường dẫn|tệp/i,
      `expected rejection for relPath=${JSON.stringify(badPath)}`
    );
  }
  // Upload attachments require a non-empty id.
  assert.match(
    validateWorkflowSteps(
      [
        {
          kind: "agent_prompt",
          sessionMode: "continue",
          prompt: "go",
          attachments: [makePromptAttachment({ kind: "upload", id: "  " })],
        },
      ],
      false
    ) ?? "",
    /id|tệp|attachment/i
  );
});

test("sanitizeStepsForTemplate and stripUploadAttachmentsFromSteps drop upload attachments", () => {
  const steps: WorkflowStepSpec[] = [
    {
      title: "Implement",
      kind: "agent_prompt",
      sessionMode: "continue",
      prompt: "Do it",
      attachments: [
        makeUploadAttachment("att-1"),
        makePromptAttachment({ relPath: "docs/a.md", name: "a.md" }),
        makeUploadAttachment("att-2"),
      ],
    },
    { title: "Gate", kind: "checkpoint" },
  ];

  const stripped = stripUploadAttachmentsFromSteps(steps);
  assert.equal(stripped.strippedUploadCount, 2);
  assert.equal(stripped.steps.length, 2);
  assert.deepEqual(
    stripped.steps[0].attachments?.map((a) => `${a.kind}:${a.relPath || a.id}`),
    ["workspace:docs/a.md"]
  );
  // Input array is not mutated.
  assert.equal(steps[0].attachments?.length, 3);

  const sanitized = sanitizeStepsForTemplate(steps);
  assert.deepEqual(
    sanitized[0].attachments?.map((a) => a.kind),
    ["workspace"]
  );

  // Steps without uploads report zero stripped count.
  const clean = stripUploadAttachmentsFromSteps([
    {
      kind: "agent_prompt",
      sessionMode: "new",
      prompt: "hi",
      attachments: [makePromptAttachment({ relPath: "a.txt", name: "a.txt" })],
    },
  ]);
  assert.equal(clean.strippedUploadCount, 0);
  assert.equal(clean.steps[0].attachments?.length, 1);
});

test("formatAttachedWorkflowPreviewSteps shows step 0 for attachment-only append", () => {
  const appendDraft = createAttachedDraftFromTemplate(
    makeTemplate({
      steps: [
        { title: "Review", kind: "agent_prompt", prompt: "Review it" },
      ],
    })
  );
  assert.deepEqual(formatAttachedWorkflowPreviewSteps(appendDraft, "", true), [
    "Yêu cầu của bạn",
    "Step 1: Review",
  ]);
  assert.deepEqual(formatAttachedWorkflowPreviewSteps(appendDraft, "", false), [
    "Step 1: Review",
  ]);
  // template_vars never prepends the composer step.
  const varsDraft = createAttachedDraftFromTemplate(
    makeTemplate({
      steps: [
        { title: "Implement", kind: "agent_prompt", prompt: "Implement {{title}}" },
      ],
    })
  );
  assert.deepEqual(formatAttachedWorkflowPreviewSteps(varsDraft, "", true), [
    "Step 1: Implement",
  ]);
});

test("WORKFLOW_STARTER_PRESETS match Go reference and build valid template attach drafts", () => {
  assert.equal(WORKFLOW_STARTER_PRESETS.length, 2);
  assert.equal(WORKFLOW_STARTER_PRESETS[0].key, "code-review-push");
  assert.equal(WORKFLOW_STARTER_PRESETS[0].steps.length, 5);
  assert.equal(WORKFLOW_STARTER_PRESETS[0].steps[1].sessionMode, "new");
  assert.equal(WORKFLOW_STARTER_PRESETS[1].key, "plan-implement-test");
  assert.equal(WORKFLOW_STARTER_PRESETS[1].steps.length, 4);

  for (const preset of WORKFLOW_STARTER_PRESETS) {
    const draft = createAttachedDraftFromTemplate(preset);
    assert.equal(draft.source, "template");
    assert.equal(draft.templateId, undefined);
    assert.equal(draft.templateName, preset.name);
    assert.equal(draft.combineMode, "template_vars");
    assert.equal(validateAttachedWorkflowDraft(draft), null);
  }
});

test("filterWorkflowTemplatesForProject and filterWorkflowTemplatesByQuery match Go scoping", () => {
  const globalTpl = makeTemplate({ id: "t-global", name: "Global Flow", defaultProjectName: "" });
  const otherTpl = makeTemplate({ id: "t-other", name: "Other Flow", defaultProjectName: "other-repo" });
  const matchTpl = makeTemplate({
    id: "t-match",
    name: "Repo Flow",
    defaultProjectName: "Agent-Desk",
    steps: [
      { title: "Run Lint", kind: "agent_prompt", prompt: "lint" },
      { title: "", kind: "checkpoint" },
    ],
  });

  const scoped = filterWorkflowTemplatesForProject(
    [globalTpl, otherTpl, matchTpl],
    { projectName: "agent-desk" }
  );
  assert.deepEqual(scoped.map((t) => t.id), ["t-match", "t-global"]);

  const scopedFromWs = filterWorkflowTemplatesForProject(
    [globalTpl, otherTpl, matchTpl],
    { workspacePath: "/Users/dev/agent-desk/" }
  );
  assert.deepEqual(scopedFromWs.map((t) => t.id), ["t-match", "t-global"]);

  assert.equal(formatWorkflowStepSummary(matchTpl.steps), "Run Lint → Cần duyệt");
  assert.equal(filterWorkflowTemplatesByQuery(scoped, "lint").length, 1);
  assert.equal(filterWorkflowTemplatesByQuery(scoped, "AGENT-DESK").length, 1);
  assert.equal(filterWorkflowTemplatesByQuery(scoped, "missing").length, 0);
});

test("makeDefaultStepSpec, combine toggle visibility, and numbered preview match Go", () => {
  const newSessionStep = makeDefaultStepSpec("agent_prompt", "new");
  assert.equal(newSessionStep.kind, "agent_prompt");
  assert.equal(newSessionStep.sessionMode, "new");

  const taskStep = makeDefaultStepSpec("update_task_status");
  assert.equal(taskStep.kind, "update_task_status");
  assert.equal(taskStep.targetStatus, "review");

  const custom = createCustomAttachedDraft();
  assert.equal(shouldShowAttachCombineToggle(custom, "Fix bug"), false);

  const presetDraft = createAttachedDraftFromTemplate(WORKFLOW_STARTER_PRESETS[1]);
  assert.equal(shouldShowAttachCombineToggle(presetDraft, "   "), false);
  assert.equal(shouldShowAttachCombineToggle(presetDraft, "Build login"), true);

  assert.match(
    formatAttachedWorkflowNumberedPreview(presetDraft, "Build login", false),
    /^1\. Plan → 2\. Approve plan → 3\. Implement & Test/
  );
});
