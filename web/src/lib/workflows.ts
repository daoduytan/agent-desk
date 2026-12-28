import {
  countUnicodeChars,
  MAX_WORKFLOW_NAME_CHARS,
  MAX_WORKFLOW_STEP_TITLE_CHARS,
  normalizePathForCompare,
  type AgentType,
  type CheckpointDecisionAction,
  type CheckpointDecisionInput,
  type Project,
  type PromptAttachment,
  type ServerStreamingTurn,
  type Session,
  type StartWorkflowRunInput,
  type WorkflowRetrySessionMode,
  type WorkflowRun,
  type WorkflowRunStatus,
  type WorkflowSessionMode,
  type WorkflowStepKind,
  type WorkflowStepSpec,
  type WorkflowStepStatus,
  type WorkflowTemplate,
  type WorkflowTemplateInput,
} from "../types.ts";
import {
  MAX_PROMPT_ATTACHMENTS,
  type ComposerAttachmentItem,
} from "./attachments.ts";

export type WorkflowTab = "runs" | "templates" | "schedules";
export type WorkflowRunFilter = "active" | "all";

/** Attachment capability exposed by a workflow step editor (Stage 2E-2). */
export type WorkflowStepAttachmentMode = "none" | "workspace_only" | "full";

export interface ParsedWorkflowRoute {
  isWorkflows: boolean;
  tab: WorkflowTab;
  runId: string | null;
}

export interface CheckpointRetryTarget {
  index: number;
  label: string;
}

export interface WorkflowRunDetailActions {
  canDirectResume: boolean;
  canRetryModes: boolean;
  canSkip: boolean;
}

export interface WorkflowProjectOption {
  projectName: string;
  workspacePath: string;
}

export const WORKFLOW_TEMPLATE_VARIABLES = [
  "{{title}}",
  "{{description}}",
  "{{prev_output}}",
  "{{checkpoint_note}}",
] as const;

export const WORKFLOW_ATTACH_SEARCH_MIN_TEMPLATES = 5;

export interface WorkflowStarterPreset {
  key: string;
  name: string;
  description: string;
  steps: WorkflowStepSpec[];
}

export const WORKFLOW_STARTER_PRESETS: readonly WorkflowStarterPreset[] = [
  {
    key: "code-review-push",
    name: "Code → Review (new session) → Approval → Push & Review Task",
    description:
      "Implement the request, open a new session for independent review, pause for approval, then commit/push and move the Task to Review.",
    steps: [
      {
        title: "Implement",
        kind: "agent_prompt",
        sessionMode: "continue",
        prompt:
          "Implement {{title}}:\n{{description}}\n\nRun relevant tests and summarize the main changes.",
      },
      {
        title: "Review in new session",
        kind: "agent_prompt",
        sessionMode: "new",
        prompt:
          "Independently review the current git changes for {{title}}. Check for bugs, edge cases, and code quality.\n\nPrevious step summary:\n{{prev_output}}",
      },
      {
        title: "Wait for approval before push",
        kind: "checkpoint",
      },
      {
        title: "Commit & Push",
        kind: "agent_prompt",
        sessionMode: "continue",
        prompt:
          "Address any review feedback (if applicable), re-run tests, commit, and push the current branch.",
      },
      {
        title: "Move Task to Review",
        kind: "update_task_status",
        targetStatus: "review",
      },
    ],
  },
  {
    key: "plan-implement-test",
    name: "Plan → Implement → Test → Complete",
    description:
      "Draft an implementation plan first, approve the plan at the checkpoint, implement with full tests, and update the Task status.",
    steps: [
      {
        title: "Plan",
        kind: "agent_prompt",
        sessionMode: "continue",
        prompt:
          "Analyze {{title}}:\n{{description}}\n\nProvide a concise step-by-step implementation plan listing files to modify and potential risks.",
      },
      {
        title: "Approve plan",
        kind: "checkpoint",
      },
      {
        title: "Implement & Test",
        kind: "agent_prompt",
        sessionMode: "continue",
        prompt:
          "Implement according to the agreed plan and run all unit tests / build checks to verify.\n\nPlan:\n{{prev_output}}",
      },
      {
        title: "Move Task to Review",
        kind: "update_task_status",
        targetStatus: "review",
      },
    ],
  },
] as const;

function workspaceBaseName(raw?: string | null): string {
  const cleaned = (raw ?? "").trim().replace(/[\\/]+$/, "");
  if (!cleaned) return "";
  const parts = cleaned.split(/[\\/]/);
  return (parts[parts.length - 1] ?? "").trim();
}

/**
 * Filters workflow templates applicable to a specific project context (Go parity):
 * - Global templates (`defaultProjectName` empty) are always included.
 * - Project-scoped templates are included ONLY when they match the target project
 *   (case-insensitive) and are sorted ahead of global templates.
 */
export function filterWorkflowTemplatesForProject(
  templates: readonly WorkflowTemplate[],
  opts?: { projectName?: string | null; workspacePath?: string | null }
): WorkflowTemplate[] {
  const targetProject = (
    (opts?.projectName ?? "").trim() ||
    workspaceBaseName(opts?.workspacePath)
  ).toLowerCase();

  const visible = templates.filter((tpl) => {
    const scope = (tpl.defaultProjectName ?? "").trim().toLowerCase();
    if (!scope) return true;
    return Boolean(targetProject) && scope === targetProject;
  });

  if (!targetProject) {
    return visible;
  }

  return [...visible].sort((a, b) => {
    const aMatch =
      (a.defaultProjectName ?? "").trim().toLowerCase() === targetProject ? 0 : 1;
    const bMatch =
      (b.defaultProjectName ?? "").trim().toLowerCase() === targetProject ? 0 : 1;
    return aMatch - bMatch;
  });
}

function formatSingleWorkflowStep(step: WorkflowStepSpec): string {
  const title = (step.title ?? "").trim();
  if (title) return title;
  if (step.kind === "checkpoint") return "Checkpoint";
  if (step.kind === "update_task_status") {
    const st = (step.targetStatus ?? "").trim();
    return st ? `Task → ${st}` : "Update task";
  }
  if (step.sessionMode === "new") return "New session";
  if (step.sessionMode === "new_sub") return "Sub-session";
  if (step.sessionMode === "existing") return "Existing session";
  return "Agent";
}

export function formatWorkflowStepSummary(
  stepOrSteps: WorkflowStepSpec | readonly WorkflowStepSpec[] | null | undefined
): string {
  if (!stepOrSteps) return "";
  if (Array.isArray(stepOrSteps)) {
    if (stepOrSteps.length === 0) return "";
    return stepOrSteps.map((step) => formatSingleWorkflowStep(step)).join(" → ");
  }
  return formatSingleWorkflowStep(stepOrSteps as WorkflowStepSpec);
}

export function filterWorkflowTemplatesByQuery(
  templates: readonly WorkflowTemplate[],
  query: string
): WorkflowTemplate[] {
  const q = query.trim().toLowerCase();
  if (!q) return [...templates];
  return templates.filter((tpl) => {
    const hay = `${tpl.name} ${tpl.defaultProjectName ?? ""} ${formatWorkflowStepSummary(tpl.steps)}`.toLowerCase();
    return hay.includes(q);
  });
}

export interface WorkflowStepCardPreview {
  primary: string;
  secondary?: string;
  isIncomplete: boolean;
}

export function getWorkflowStepPreviewTexts(
  step: WorkflowStepSpec
): WorkflowStepCardPreview {
  const title = (step.title ?? "").trim();
  if (step.kind === "checkpoint") {
    return {
      primary: title || "Checkpoint",
      isIncomplete: false,
    };
  }
  if (step.kind === "update_task_status") {
    const st = (step.targetStatus ?? "").trim();
    return {
      primary: title || (st ? `Task → ${st}` : "Update task status"),
      isIncomplete: false,
    };
  }
  const firstLine = (step.prompt ?? "")
    .split(/\r?\n/)
    .map((part) => part.trim())
    .find((part) => part.length > 0);
  const attCount = step.attachments?.length ?? 0;
  const contentPreview =
    (firstLine ? truncateUnicodeChars(firstLine, 72) : "") ||
    (attCount > 0 ? `${attCount} attachment${attCount === 1 ? "" : "s"}` : "");
  const missingContent = !(step.prompt ?? "").trim() && attCount === 0;
  const missingTarget =
    step.sessionMode === "existing" && !(step.targetSessionId ?? "").trim();
  const isIncomplete = missingContent || missingTarget;

  if (title) {
    return {
      primary: title,
      secondary: contentPreview || undefined,
      isIncomplete,
    };
  }
  if (contentPreview) {
    return {
      primary: contentPreview,
      isIncomplete,
    };
  }
  return {
    primary: "No prompt entered...",
    isIncomplete: true,
  };
}

export function parseWorkflowRouteFromHash(hash: string): ParsedWorkflowRoute {
  const cleaned = hash.replace(/^#/, "");
  const qIndex = cleaned.indexOf("?");
  const rawPath = qIndex >= 0 ? cleaned.slice(0, qIndex) : cleaned;
  const rawQuery = qIndex >= 0 ? cleaned.slice(qIndex + 1) : "";

  if (rawPath !== "/workflows" && rawPath !== "/workflows/") {
    return { isWorkflows: false, tab: "runs", runId: null };
  }

  const params = new URLSearchParams(rawQuery);
  const rawTab = (params.get("tab") ?? "").trim().toLowerCase();
  const tab: WorkflowTab =
    rawTab === "templates"
      ? "templates"
      : rawTab === "schedules"
        ? "schedules"
        : "runs";
  const rawRun = (params.get("run") ?? "").trim();
  const runId = rawRun.length > 0 ? rawRun : null;

  return { isWorkflows: true, tab, runId };
}

export function hashForWorkflows(opts?: {
  tab?: WorkflowTab;
  runId?: string | null;
}): string {
  const tab: WorkflowTab =
    opts?.tab === "templates" || opts?.tab === "schedules"
      ? opts.tab
      : "runs";
  const runId = opts?.runId?.trim() ?? "";

  if (runId.length > 0) {
    const params = new URLSearchParams();
    params.set("tab", tab);
    params.set("run", runId);
    return `#/workflows?${params.toString()}`;
  }
  if (tab === "templates") {
    return "#/workflows?tab=templates";
  }
  if (tab === "schedules") {
    return "#/workflows?tab=schedules";
  }
  return "#/workflows";
}

export function isActiveWorkflowRun(
  run: Pick<WorkflowRun, "status"> | null | undefined
): boolean {
  if (!run) return false;
  return (
    run.status === "running" ||
    run.status === "waiting_checkpoint" ||
    run.status === "paused"
  );
}

export function workflowRunReferencesSession(
  run: WorkflowRun,
  sessionId: string
): boolean {
  const sid = sessionId.trim();
  if (!sid) return false;

  if (
    (run.currentSessionId?.trim() ?? "") === sid ||
    (run.waitingTargetSessionId?.trim() ?? "") === sid ||
    (run.attachedSessionId?.trim() ?? "") === sid ||
    (run.parentSessionId?.trim() ?? "") === sid
  ) {
    return true;
  }

  if ((run.sessionIds ?? []).some((id) => id.trim() === sid)) {
    return true;
  }

  return (run.steps ?? []).some(
    (step) =>
      (step.sessionId?.trim() ?? "") === sid ||
      (step.targetSessionId?.trim() ?? "") === sid
  );
}

export function getActiveWorkflowForSession(
  runs: readonly WorkflowRun[] | null | undefined,
  sessionId: string | null | undefined
): WorkflowRun | null {
  const sid = sessionId?.trim() ?? "";
  if (!sid || !Array.isArray(runs) || runs.length === 0) {
    return null;
  }

  let fallback: WorkflowRun | null = null;
  for (const run of runs) {
    if (!isActiveWorkflowRun(run)) continue;
    if ((run.currentSessionId?.trim() ?? "") === sid) {
      return run;
    }
    if (!fallback && workflowRunReferencesSession(run, sid)) {
      fallback = run;
    }
  }
  return fallback;
}

function isSingleRunLockingSession(run: WorkflowRun, sid: string): boolean {
  if (
    run.status !== "running" ||
    run.waitingCurrentTurn ||
    (run.waitingTargetSessionId?.trim() ?? "").length > 0 ||
    (run.currentSessionId?.trim() ?? "") !== sid
  ) {
    return false;
  }
  const steps = run.steps ?? [];
  if (
    !Number.isInteger(run.currentStepIndex) ||
    run.currentStepIndex < 0 ||
    run.currentStepIndex >= steps.length
  ) {
    return false;
  }
  const step = steps[run.currentStepIndex];
  if (!step || step.kind !== "agent_prompt" || step.status !== "running") {
    return false;
  }
  const stepSid = step.sessionId?.trim() ?? "";
  return stepSid === sid;
}

export function isSessionLockedByWorkflow(
  runOrRuns: WorkflowRun | readonly WorkflowRun[] | null | undefined,
  sessionId: string | null | undefined
): boolean {
  const sid = sessionId?.trim() ?? "";
  if (!sid || !runOrRuns) return false;
  if (Array.isArray(runOrRuns)) {
    return runOrRuns.some((run) => isSingleRunLockingSession(run, sid));
  }
  return isSingleRunLockingSession(runOrRuns as WorkflowRun, sid);
}

export function workflowRunStatusLabel(status: WorkflowRunStatus): string {
  switch (status) {
    case "running":
      return "Running";
    case "waiting_checkpoint":
      return "Waiting Approval";
    case "paused":
      return "Paused";
    case "completed":
      return "Completed";
    case "failed":
      return "Failed";
    case "cancelled":
      return "Cancelled";
  }
}

export function workflowStepStatusLabel(status: WorkflowStepStatus): string {
  switch (status) {
    case "pending":
      return "Pending";
    case "running":
      return "Running";
    case "waiting":
      return "Waiting";
    case "completed":
      return "Completed";
    case "failed":
      return "Failed";
    case "skipped":
      return "Skipped";
  }
}

export function workflowSessionModeLabel(
  mode?: WorkflowSessionMode | string | null
): string {
  switch (mode) {
    case "new":
      return "New Session";
    case "new_sub":
      return "Subagent Session";
    case "existing":
      return "Existing Session";
    case "continue":
    default:
      return "Continue Session";
  }
}

export function workflowStepKindLabel(
  step: Pick<WorkflowStepSpec, "kind" | "sessionMode" | "targetStatus">
): string {
  if (step.kind === "checkpoint") return "Checkpoint";
  if (step.kind === "update_task_status") {
    const target = step.targetStatus?.trim();
    return target ? `Task → ${target}` : "Update Task";
  }
  return workflowSessionModeLabel(step.sessionMode ?? "continue");
}

export function workflowStepDisplayTitle(
  step: Pick<WorkflowStepSpec, "title" | "kind" | "sessionMode" | "targetStatus">,
  index: number
): string {
  const stepNum = index + 1;
  const rawTitle = step.title?.trim() ?? "";
  const base =
    rawTitle.length > 0
      ? rawTitle
      : step.kind === "checkpoint"
        ? "Checkpoint"
        : step.kind === "update_task_status"
          ? "Update Task"
          : workflowSessionModeLabel(step.sessionMode ?? "continue");
  return `Step ${stepNum}: ${base}`;
}

export function workflowRunProgressLabel(
  run: Pick<WorkflowRun, "status" | "waitingCurrentTurn" | "currentStepIndex" | "steps">
): string {
  const total = run.steps?.length ?? 0;
  if (run.waitingCurrentTurn) {
    return `Waiting for current turn (${total} steps)`;
  }
  if (total === 0) {
    return "0 steps";
  }
  if (run.status === "completed") {
    return `Completed ${total}/${total}`;
  }
  const safeIdx = Number.isFinite(run.currentStepIndex)
    ? Math.max(0, Math.floor(run.currentStepIndex))
    : 0;
  return `Step ${Math.min(safeIdx + 1, total)}/${total}`;
}

export function countActiveWorkflowRuns(
  runs: readonly WorkflowRun[] | null | undefined
): number {
  if (!Array.isArray(runs) || runs.length === 0) return 0;
  let count = 0;
  for (const run of runs) {
    if (isActiveWorkflowRun(run)) count += 1;
  }
  return count;
}

export function filterWorkflowRuns(
  runs: readonly WorkflowRun[] | null | undefined,
  filter: WorkflowRunFilter
): WorkflowRun[] {
  if (!Array.isArray(runs) || runs.length === 0) return [];
  if (filter === "active") {
    return runs.filter((run) => isActiveWorkflowRun(run));
  }
  return [...runs];
}

export function getCheckpointRetryTargets(
  run: WorkflowRun | null | undefined
): CheckpointRetryTarget[] {
  if (!run || run.status !== "waiting_checkpoint") return [];
  const steps = run.steps ?? [];
  const cpIdx = run.currentStepIndex;
  if (!Number.isInteger(cpIdx) || cpIdx < 0 || cpIdx >= steps.length) {
    return [];
  }
  if (steps[cpIdx]?.kind !== "checkpoint") {
    return [];
  }

  const targets: CheckpointRetryTarget[] = [];
  for (let i = 0; i < cpIdx; i += 1) {
    const step = steps[i];
    if (step && step.kind === "agent_prompt") {
      targets.push({
        index: i,
        label: workflowStepDisplayTitle(step, i),
      });
    }
  }
  return targets;
}

export function getLatestCheckpointPreviewOutput(
  run: WorkflowRun | null | undefined
): string {
  if (!run) return "";
  const steps = run.steps ?? [];
  const limit = Number.isInteger(run.currentStepIndex)
    ? Math.min(Math.max(run.currentStepIndex, 0), steps.length)
    : steps.length;
  for (let i = limit - 1; i >= 0; i -= 1) {
    const step = steps[i];
    const summary = step?.outputSummary?.trim() ?? "";
    if (step?.kind === "agent_prompt" && summary.length > 0) {
      return summary;
    }
  }
  return run.initialOutput?.trim() ?? "";
}

export function getWorkflowRunDetailActions(
  run: WorkflowRun | null | undefined
): WorkflowRunDetailActions | null {
  if (!run || (run.status !== "paused" && run.status !== "failed")) {
    return null;
  }
  const steps = run.steps ?? [];
  const currentStep =
    Number.isInteger(run.currentStepIndex) &&
    run.currentStepIndex >= 0 &&
    run.currentStepIndex < steps.length
      ? steps[run.currentStepIndex]
      : undefined;
  const hasWaitingTarget = (run.waitingTargetSessionId?.trim() ?? "").length > 0;

  const canRetryModes =
    !run.waitingCurrentTurn &&
    !hasWaitingTarget &&
    currentStep?.kind === "agent_prompt" &&
    (currentStep.status === "failed" || currentStep.status === "pending");

  const canDirectResume =
    !canRetryModes &&
    (run.waitingCurrentTurn ||
      hasWaitingTarget ||
      !currentStep ||
      currentStep.status === "running" ||
      currentStep.status === "pending" ||
      currentStep.status === "waiting" ||
      currentStep.status === "completed" ||
      currentStep.status === "skipped");

  const canSkip =
    !run.waitingCurrentTurn &&
    (hasWaitingTarget ||
      currentStep?.status === "failed" ||
      currentStep?.status === "pending");

  return { canDirectResume, canRetryModes, canSkip };
}

export function buildCheckpointDecisionPayload(params: {
  action: CheckpointDecisionAction;
  note?: string;
  targetStepIndex?: number;
  retrySessionMode?: WorkflowRetrySessionMode;
}): CheckpointDecisionInput {
  const payload: CheckpointDecisionInput = {
    action: params.action,
  };
  const trimmedNote = params.note?.trim() ?? "";
  if (trimmedNote.length > 0) {
    payload.note = trimmedNote;
  }
  if (params.action === "retry") {
    if (
      params.targetStepIndex !== undefined &&
      Number.isInteger(params.targetStepIndex) &&
      params.targetStepIndex >= 0
    ) {
      payload.targetStepIndex = params.targetStepIndex;
    }
    payload.retrySessionMode = params.retrySessionMode ?? "reuse";
  }
  return payload;
}

export function appendVariableToken(existing: string, token: string): string {
  const clean = token.trim();
  if (!clean) return existing;
  if (!existing) return clean;
  const lastChar = existing.slice(-1);
  return /\s/.test(lastChar) ? `${existing}${clean}` : `${existing} ${clean}`;
}

export function usesTemplateVariables(
  steps: readonly Pick<WorkflowStepSpec, "kind" | "prompt">[] | null | undefined
): boolean {
  if (!Array.isArray(steps)) return false;
  return steps.some(
    (step) =>
      step.kind === "agent_prompt" &&
      ((step.prompt ?? "").includes("{{title}}") ||
        (step.prompt ?? "").includes("{{description}}"))
  );
}

export function makeDefaultStepSpec(
  kind: WorkflowStepKind = "agent_prompt",
  sessionMode: WorkflowSessionMode = "continue"
): WorkflowStepSpec {
  if (kind === "checkpoint") {
    return {
      id: "",
      title: "Checkpoint",
      kind: "checkpoint",
    };
  }
  if (kind === "update_task_status") {
    return {
      id: "",
      title: "",
      kind: "update_task_status",
      targetStatus: "review",
    };
  }
  return {
    id: "",
    title: "",
    kind: "agent_prompt",
    sessionMode,
    prompt: "",
    model: "",
  };
}

function isUploadAttachment(att: PromptAttachment): boolean {
  return (att.kind ?? "").trim().toLowerCase() === "upload";
}

/**
 * Strips `upload` attachments from workflow steps for template persistence.
 * Reusable templates only keep `workspace` (`@`) attachments; uploaded files
 * are client-side drafts that cannot be shared across projects/runs.
 */
export function stripUploadAttachmentsFromSteps(
  steps: readonly WorkflowStepSpec[] | null | undefined
): { steps: WorkflowStepSpec[]; strippedUploadCount: number } {
  if (!Array.isArray(steps) || steps.length === 0) {
    return {
      steps: [makeDefaultStepSpec("agent_prompt")],
      strippedUploadCount: 0,
    };
  }
  let strippedUploadCount = 0;
  const cleaned = steps.map((step) => {
    if (step.kind === "checkpoint") {
      return {
        id: step.id ?? "",
        title: step.title ?? "",
        kind: "checkpoint" as const,
      };
    }
    if (step.kind === "update_task_status") {
      return {
        id: step.id ?? "",
        title: step.title ?? "",
        kind: "update_task_status" as const,
        targetStatus: step.targetStatus ?? "review",
      };
    }
    const kept = (step.attachments ?? []).filter((att: PromptAttachment) => {
      if (isUploadAttachment(att)) {
        strippedUploadCount += 1;
        return false;
      }
      return true;
    });
    const mode: WorkflowSessionMode =
      step.sessionMode === "new" || step.sessionMode === "new_sub"
        ? step.sessionMode
        : "continue";
    return {
      id: step.id ?? "",
      title: step.title ?? "",
      kind: "agent_prompt" as const,
      sessionMode: mode,
      prompt: step.prompt ?? "",
      model: step.model ?? "",
      hiddenContext: step.hiddenContext,
      subagentId: step.subagentId,
      attachments:
        kept.length > 0
          ? kept.map((att: PromptAttachment) => ({ ...att }))
          : undefined,
    };
  });
  return { steps: cleaned, strippedUploadCount };
}

export function sanitizeStepsForTemplate(
  steps: readonly WorkflowStepSpec[] | null | undefined
): WorkflowStepSpec[] {
  return stripUploadAttachmentsFromSteps(steps).steps;
}

export function cleanStepSpecForSubmit(
  step: WorkflowStepSpec,
  isTemplate: boolean
): WorkflowStepSpec {
  const cleanTitle = step.title?.trim() ?? "";
  if (step.kind === "checkpoint") {
    return {
      ...(step.id?.trim() ? { id: step.id.trim() } : {}),
      ...(cleanTitle ? { title: cleanTitle } : {}),
      kind: "checkpoint",
    };
  }
  if (step.kind === "update_task_status") {
    return {
      ...(step.id?.trim() ? { id: step.id.trim() } : {}),
      ...(cleanTitle ? { title: cleanTitle } : {}),
      kind: "update_task_status",
      targetStatus: step.targetStatus?.trim() || "review",
    };
  }
  const mode: WorkflowSessionMode =
    isTemplate && step.sessionMode === "existing"
      ? "continue"
      : step.sessionMode ?? "continue";
  const model = mode !== "existing" ? step.model?.trim() ?? "" : "";
  const targetSessionId =
    mode === "existing" ? step.targetSessionId?.trim() ?? "" : "";
  // Templates persist only workspace (`@`) attachments — uploads are stripped.
  const submitAttachments = isTemplate
    ? (step.attachments ?? []).filter((att) => !isUploadAttachment(att))
    : step.attachments;
  return {
    ...(step.id?.trim() ? { id: step.id.trim() } : {}),
    ...(cleanTitle ? { title: cleanTitle } : {}),
    kind: "agent_prompt",
    prompt: step.prompt ?? "",
    sessionMode: mode,
    ...(targetSessionId ? { targetSessionId } : {}),
    ...(model ? { model } : {}),
    ...(step.hiddenContext?.trim()
      ? { hiddenContext: step.hiddenContext.trim() }
      : {}),
    ...(step.subagentId?.trim() ? { subagentId: step.subagentId.trim() } : {}),
    ...(submitAttachments && submitAttachments.length > 0
      ? { attachments: submitAttachments }
      : {}),
  };
}

function isValidWorkspaceAttachmentPath(relPath: string): boolean {
  const rel = relPath.trim().replace(/\\/g, "/");
  if (!rel || rel.startsWith("/") || rel.startsWith("~")) return false;
  if (/^[A-Za-z]:\//.test(rel)) return false;
  return !rel.split("/").includes("..");
}

/** Mirrors core `validate_workflow_step_specs` attachment rules (Stage 2E-2). */
function validateStepAttachments(
  attachments: readonly PromptAttachment[] | undefined,
  stepNum: number,
  isTemplate: boolean
): string | null {
  if (!attachments || attachments.length === 0) return null;
  if (attachments.length > MAX_PROMPT_ATTACHMENTS) {
    return `Step ${stepNum} allows at most ${MAX_PROMPT_ATTACHMENTS} attachments.`;
  }
  for (let i = 0; i < attachments.length; i += 1) {
    const att = attachments[i];
    const attNum = i + 1;
    const kind = (att.kind ?? "").trim().toLowerCase();
    if (kind !== "upload" && kind !== "workspace") {
      return `Step ${stepNum} attachment ${attNum} has an invalid type.`;
    }
    if (
      (att.id ?? "").includes("\0") ||
      (att.name ?? "").includes("\0") ||
      (att.relPath ?? "").includes("\0") ||
      (att.mimeType ?? "").includes("\0")
    ) {
      return `Step ${stepNum} attachment ${attNum} contains an invalid NUL character.`;
    }
    if (kind === "upload") {
      if (isTemplate) {
        return `Step ${stepNum}: templates do not support uploaded files — use @ workspace files only.`;
      }
      if (!(att.id ?? "").trim()) {
        return `Step ${stepNum} attachment ${attNum} is missing an id.`;
      }
    } else if (!isValidWorkspaceAttachmentPath(att.relPath ?? "")) {
      return `Step ${stepNum} attachment ${attNum} has an invalid workspace path.`;
    }
  }
  return null;
}

export function validateWorkflowSteps(
  steps: readonly WorkflowStepSpec[] | null | undefined,
  isTemplate: boolean,
  allowEmpty = false
): string | null {
  if (!Array.isArray(steps) || steps.length === 0) {
    return allowEmpty ? null : "Workflow must have at least 1 step.";
  }
  for (let i = 0; i < steps.length; i += 1) {
    const step = steps[i];
    const num = i + 1;
    const title = step.title ?? "";
    const prompt = step.prompt ?? "";
    const attachments = step.attachments ?? [];
    if (title.includes("\0") || prompt.includes("\0")) {
      return `Step ${num} contains an invalid NUL character.`;
    }
    if (countUnicodeChars(title.trim()) > MAX_WORKFLOW_STEP_TITLE_CHARS) {
      return `Step ${num} title must be at most ${MAX_WORKFLOW_STEP_TITLE_CHARS} characters.`;
    }
    if (step.kind !== "agent_prompt") {
      if (attachments.length > 0) {
        return `Step ${num} only supports attachments on Agent steps.`;
      }
      continue;
    }
    if (prompt.trim().length === 0 && attachments.length === 0) {
      return `Step ${num} (Agent) requires a prompt or attachment.`;
    }
    const attError = validateStepAttachments(attachments, num, isTemplate);
    if (attError) {
      return attError;
    }
    if (isTemplate && step.sessionMode === "existing") {
      return `Step ${num} cannot use 'existing' mode in a reusable template.`;
    }
    if (
      !isTemplate &&
      step.sessionMode === "existing" &&
      !(step.targetSessionId?.trim())
    ) {
      return `Step ${num} requires a target session.`;
    }
  }
  return null;
}

export function buildWorkflowTemplateInput(params: {
  name: string;
  description?: string;
  defaultProjectName?: string;
  autoApprove: boolean;
  steps: readonly WorkflowStepSpec[];
}): { input?: WorkflowTemplateInput; error?: string } {
  const cleanName = params.name.trim();
  if (!cleanName) {
    return { error: "Template name cannot be empty." };
  }
  if (
    cleanName.includes("\0") ||
    (params.description ?? "").includes("\0") ||
    (params.defaultProjectName ?? "").includes("\0")
  ) {
    return { error: "Template content must not contain NUL characters." };
  }
  if (countUnicodeChars(cleanName) > MAX_WORKFLOW_NAME_CHARS) {
    return {
      error: `Template name must be at most ${MAX_WORKFLOW_NAME_CHARS} characters.`,
    };
  }
  const stepError = validateWorkflowSteps(params.steps, true);
  if (stepError) {
    return { error: stepError };
  }
  return {
    input: {
      name: cleanName,
      description: params.description?.trim() ?? "",
      defaultProjectName: params.defaultProjectName?.trim() ?? "",
      autoApprove: params.autoApprove,
      steps: params.steps.map((step) => cleanStepSpecForSubmit(step, true)),
    },
  };
}

export function buildStartWorkflowRunInput(params: {
  mode: "template" | "custom";
  templateId?: string;
  templates: readonly WorkflowTemplate[];
  customSteps: readonly WorkflowStepSpec[];
  name?: string;
  workspacePath: string;
  projectName?: string;
  attachSessionId?: string;
  sessionTitle?: string;
  autoApprove: boolean;
  inputTitle?: string;
  inputDescription?: string;
}): { input?: StartWorkflowRunInput; error?: string } {
  const ws = params.workspacePath.trim();
  if (!ws) {
    return { error: "Please select a project (workspace) to run the workflow." };
  }
  const cleanName = params.name?.trim() ?? "";
  if (
    cleanName.includes("\0") ||
    (params.sessionTitle ?? "").includes("\0") ||
    (params.inputTitle ?? "").includes("\0") ||
    (params.inputDescription ?? "").includes("\0")
  ) {
    return { error: "Workflow input must not contain NUL characters." };
  }
  if (countUnicodeChars(cleanName) > MAX_WORKFLOW_NAME_CHARS) {
    return {
      error: `Workflow run name must be at most ${MAX_WORKFLOW_NAME_CHARS} characters.`,
    };
  }

  let templateId: string | undefined;
  let steps: WorkflowStepSpec[] | undefined;

  if (params.mode === "template") {
    const tid = params.templateId?.trim() ?? "";
    if (!tid) {
      return { error: "Please select a workflow template." };
    }
    if (!params.templates.some((tpl) => tpl.id === tid)) {
      return { error: "The selected workflow template no longer exists." };
    }
    templateId = tid;
  } else {
    const stepErr = validateWorkflowSteps(params.customSteps, false);
    if (stepErr) {
      return { error: stepErr };
    }
    steps = params.customSteps.map((step) => cleanStepSpecForSubmit(step, false));
  }

  const fallbackProj = ws.split("/").filter(Boolean).pop() ?? "";
  const projName = params.projectName?.trim() || fallbackProj;

  return {
    input: {
      ...(cleanName ? { name: cleanName } : {}),
      ...(templateId ? { templateId } : {}),
      workspacePath: ws,
      ...(projName ? { projectName: projName } : {}),
      ...(params.attachSessionId?.trim()
        ? { attachSessionId: params.attachSessionId.trim() }
        : {}),
      ...(params.sessionTitle?.trim()
        ? { sessionTitle: params.sessionTitle.trim() }
        : {}),
      autoApprove: params.autoApprove,
      ...(params.inputTitle?.trim()
        ? { inputTitle: params.inputTitle.trim() }
        : {}),
      ...(params.inputDescription?.trim()
        ? { inputDescription: params.inputDescription.trim() }
        : {}),
      ...(steps ? { steps } : {}),
    },
  };
}

export function collectWorkflowProjectOptions(
  projects: readonly Project[],
  sessions: readonly Session[]
): WorkflowProjectOption[] {
  const byNorm = new Map<string, WorkflowProjectOption>();
  const norm = (raw: string) => {
    const trimmed = raw.trim();
    if (trimmed === "/") return "/";
    return trimmed.replace(/\/+$/, "").toLowerCase();
  };

  for (const proj of projects) {
    const ws = proj.path.trim();
    const key = norm(ws);
    if (!key || byNorm.has(key)) continue;
    const name = proj.name.trim() || ws.split("/").filter(Boolean).pop() || ws;
    byNorm.set(key, { projectName: name, workspacePath: ws });
  }

  for (const sess of sessions) {
    const ws = sess.workspacePath.trim();
    const key = norm(ws);
    if (!key || byNorm.has(key)) continue;
    const name =
      sess.projectName.trim() || ws.split("/").filter(Boolean).pop() || ws;
    byNorm.set(key, { projectName: name, workspacePath: ws });
  }

  return Array.from(byNorm.values()).sort(
    (a, b) =>
      a.projectName.localeCompare(b.projectName, undefined, {
        sensitivity: "base",
      }) || a.workspacePath.localeCompare(b.workspacePath)
  );
}

export interface WorkflowAttachDraft {
  source: "template" | "custom";
  templateId?: string;
  templateName?: string;
  combineMode: "append" | "template_vars";
  steps: WorkflowStepSpec[];
}

export interface WorkflowTargetSession {
  session: Session;
  inWorkflow: boolean;
  externalRunning: boolean;
  localRunning: boolean;
  statusHint: string;
  disabledReason: string | null;
}

export interface CollectWorkflowTargetSessionsContext {
  workspacePath?: string;
  streamingTurns?: Readonly<Record<string, ServerStreamingTurn>>;
  excludeSessionId?: string;
}

export interface BuildAttachedWorkflowRunParams {
  draft: WorkflowAttachDraft;
  prompt: string;
  workspacePath: string;
  projectName?: string;
  nodeId?: string;
  attachSessionId?: string;
  parentSessionId?: string;
  groupId?: string;
  sessionTitle?: string;
  defaultAgent?: AgentType | null;
  autoApprove?: boolean;
  firstStepSessionMode?: WorkflowSessionMode;
  /** Ready composer attachments merged into the run (Stage 2E-2). */
  attachments?: readonly PromptAttachment[];
}

function truncateUnicodeChars(text: string, maxChars: number): string {
  if (maxChars <= 0 || !text) return "";
  const chars = Array.from(text);
  if (chars.length <= maxChars) return text;
  return chars.slice(0, maxChars).join("");
}

function firstNonEmptyLine(text: string, maxChars: number): string {
  for (const rawLine of text.split(/\r?\n/)) {
    const trimmed = rawLine.trim();
    if (trimmed.length > 0) {
      return truncateUnicodeChars(trimmed, maxChars);
    }
  }
  return "";
}

function stripStepForAttachDraft(step: WorkflowStepSpec): WorkflowStepSpec {
  if (step.kind === "checkpoint") {
    return {
      kind: "checkpoint",
      ...(step.title !== undefined ? { title: step.title } : {}),
    };
  }
  if (step.kind === "update_task_status") {
    return {
      kind: "update_task_status",
      ...(step.title !== undefined ? { title: step.title } : {}),
      targetStatus: step.targetStatus ?? "review",
    };
  }
  const mode: WorkflowSessionMode =
    step.sessionMode === "new" || step.sessionMode === "new_sub"
      ? step.sessionMode
      : "continue";
  return {
    kind: "agent_prompt",
    ...(step.title !== undefined ? { title: step.title } : {}),
    prompt: step.prompt ?? "",
    sessionMode: mode,
    ...(step.model !== undefined ? { model: step.model } : {}),
    ...(step.hiddenContext !== undefined ? { hiddenContext: step.hiddenContext } : {}),
    ...(step.subagentId !== undefined ? { subagentId: step.subagentId } : {}),
    ...(step.agentType !== undefined ? { agentType: step.agentType } : {}),
    ...(step.attachments
      ? { attachments: step.attachments.map((att) => ({ ...att })) }
      : {}),
  };
}

function forceFirstStepSessionMode(
  steps: WorkflowStepSpec[],
  mode?: WorkflowSessionMode
): WorkflowStepSpec[] {
  if (!mode || steps.length === 0) return steps;
  const first = steps[0];
  if (
    first.kind !== "agent_prompt" ||
    first.sessionMode === "existing" ||
    (mode === "new" && first.sessionMode === "new_sub")
  ) {
    return steps;
  }
  return [{ ...first, sessionMode: mode }, ...steps.slice(1)];
}

export function createAttachedDraftFromTemplate(
  tpl: WorkflowTemplate | WorkflowStarterPreset
): WorkflowAttachDraft {
  const steps = (tpl.steps ?? []).map(stripStepForAttachDraft);
  return {
    source: "template",
    templateId: "id" in tpl && tpl.id ? tpl.id : undefined,
    templateName: tpl.name,
    combineMode: usesTemplateVariables(steps) ? "template_vars" : "append",
    steps,
  };
}

export function createCustomAttachedDraft(): WorkflowAttachDraft {
  return {
    source: "custom",
    combineMode: "append",
    steps: [makeDefaultStepSpec("agent_prompt")],
  };
}

export function createExistingSessionAttachedDraft(
  session: Pick<Session, "id" | "title">
): WorkflowAttachDraft {
  const sid = session.id.trim();
  const title = session.title.trim();
  const label = title.length > 0 ? `Handoff: ${title}` : `Handoff: ${sid}`;
  return {
    source: "custom",
    combineMode: "append",
    steps: [
      {
        ...makeDefaultStepSpec("agent_prompt"),
        title: truncateUnicodeChars(label, 60),
        sessionMode: "existing",
        targetSessionId: sid,
      },
    ],
  };
}

export function validateAttachedWorkflowDraft(
  draft: WorkflowAttachDraft
): string | null {
  return validateWorkflowSteps(draft.steps, false);
}

export function canSubmitComposer({
  prompt,
  attachDraft,
  sending,
  attachments,
}: {
  prompt: string;
  attachDraft: WorkflowAttachDraft | null;
  sending: boolean;
  attachments?: readonly ComposerAttachmentItem[];
}): boolean {
  if (sending) return false;
  const items = attachments ?? [];
  // Any chip still uploading or in error blocks submission until resolved/removed.
  if (items.some((item) => item.status === "uploading" || item.status === "error")) {
    return false;
  }
  const hasReadyAttachment = items.some(
    (item) => item.status === "ready" && Boolean(item.attachment)
  );
  return prompt.trim().length > 0 || hasReadyAttachment || attachDraft !== null;
}

export function shouldShowComposerSendButton({
  isRunning,
  hasAttachDraft,
  hasActiveWorkflow,
  canSendPrompt,
  workflowLocked,
}: {
  isRunning: boolean;
  hasAttachDraft: boolean;
  hasActiveWorkflow: boolean;
  canSendPrompt: boolean;
  workflowLocked: boolean;
}): boolean {
  if (!canSendPrompt || workflowLocked) return false;
  if (!isRunning) return true;
  return hasAttachDraft && !hasActiveWorkflow;
}

export type ComposerSubmitMode = "prompt" | "attach" | "attach_conflict";

export function resolveComposerSubmitMode({
  attachDraft,
  hasActiveWorkflow,
}: {
  attachDraft: WorkflowAttachDraft | null;
  hasActiveWorkflow: boolean;
}): ComposerSubmitMode {
  if (attachDraft) {
    return hasActiveWorkflow ? "attach_conflict" : "attach";
  }
  return "prompt";
}

export function shouldShowAttachCombineToggle(
  draft: WorkflowAttachDraft | null | undefined,
  prompt: string
): boolean {
  return Boolean(draft && draft.source === "template" && prompt.trim().length > 0);
}

export function formatAttachedWorkflowNumberedPreview(
  draft: WorkflowAttachDraft,
  prompt: string,
  hasComposerAttachments = false
): string {
  const labels: string[] = [];
  if (
    draft.combineMode === "append" &&
    (prompt.trim().length > 0 || hasComposerAttachments)
  ) {
    labels.push("Your request");
  }
  for (const step of draft.steps ?? []) {
    labels.push(formatSingleWorkflowStep(step));
  }
  return labels.map((label, idx) => `${idx + 1}. ${label}`).join(" → ");
}

export function formatAttachedWorkflowPreviewSteps(
  draft: WorkflowAttachDraft,
  prompt: string,
  hasComposerAttachments = false
): string[] {
  const baseSteps = (draft.steps ?? []).map((step, index) =>
    workflowStepDisplayTitle(step, index)
  );
  if (
    draft.combineMode === "append" &&
    (prompt.trim().length > 0 || hasComposerAttachments)
  ) {
    return ["Your request", ...baseSteps];
  }
  return baseSteps;
}

function attachmentDedupeKey(att: PromptAttachment): string {
  const kind = (att.kind ?? "").trim().toLowerCase();
  if (kind === "upload") {
    return `upload:${(att.id ?? "").trim()}`;
  }
  return `workspace:${(att.relPath ?? "").trim().replace(/\\/g, "/")}`;
}

/** Dedupes attachments preserving order (mirrors core step normalization). */
function dedupePromptAttachments(
  list: readonly PromptAttachment[]
): PromptAttachment[] {
  const seen = new Set<string>();
  const out: PromptAttachment[] = [];
  for (const att of list) {
    const key = attachmentDedupeKey(att);
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(att);
  }
  return out;
}

export function buildAttachedWorkflowRunInput(
  params: BuildAttachedWorkflowRunParams
): { input?: StartWorkflowRunInput; error?: string } {
  const ws = params.workspacePath.trim();
  if (!ws) {
    return { error: "Please select a project (workspace) to run the workflow." };
  }

  const promptText = params.prompt.trim();
  const composerAttachments = (params.attachments ?? []).map((att) => ({
    ...att,
  }));
  let steps: WorkflowStepSpec[] = (params.draft.steps ?? []).map((step) => ({
    ...step,
  }));
  if (params.draft.combineMode === "append") {
    if (promptText.length > 0 || composerAttachments.length > 0) {
      steps.unshift({
        title: firstNonEmptyLine(promptText, 60),
        kind: "agent_prompt",
        prompt: promptText,
        sessionMode: params.firstStepSessionMode ?? "continue",
        ...(composerAttachments.length > 0
          ? { attachments: composerAttachments }
          : {}),
      });
    }
  } else if (composerAttachments.length > 0) {
    // template_vars: merge composer attachments into the first agent_prompt step.
    const targetIdx = steps.findIndex((step) => step.kind === "agent_prompt");
    if (targetIdx < 0) {
      return {
        error:
          "Workflow chain has no Agent step to receive attachments from Composer.",
      };
    }
    steps = steps.map((step, idx) => {
      if (idx !== targetIdx) return step;
      const merged = dedupePromptAttachments([
        ...(step.attachments ?? []),
        ...composerAttachments,
      ]);
      return { ...step, attachments: merged };
    });
  }
  steps = forceFirstStepSessionMode(steps, params.firstStepSessionMode);

  const stepError = validateWorkflowSteps(steps, false);
  if (stepError) {
    return { error: stepError };
  }
  const cleanedSteps = steps.map((step) => cleanStepSpecForSubmit(step, false));

  const inputTitle = promptText ? firstNonEmptyLine(promptText, 80) : "";
  const inputDescription = promptText;
  const promptShortTitle = firstNonEmptyLine(promptText, 60);
  const templateName = params.draft.templateName?.trim() ?? "";

  const shortTitle =
    !templateName && !promptShortTitle
      ? truncateUnicodeChars(cleanedSteps[0]?.title?.trim() ?? "", 60)
      : promptShortTitle;
  const rawName = templateName
    ? shortTitle
      ? `${templateName} · ${shortTitle}`
      : templateName
    : shortTitle;

  if (
    rawName.includes("\0") ||
    inputTitle.includes("\0") ||
    inputDescription.includes("\0") ||
    (params.sessionTitle ?? "").includes("\0") ||
    params.workspacePath.includes("\0") ||
    (params.projectName ?? "").includes("\0")
  ) {
    return { error: "Workflow input must not contain NUL characters." };
  }

  const name = truncateUnicodeChars(rawName, 80);
  const templateId =
    params.draft.source === "template"
      ? (params.draft.templateId?.trim() ?? "")
      : "";
  const fallbackProj = ws.split("/").filter(Boolean).pop() ?? "";
  const projectName = params.projectName?.trim() || fallbackProj;

  return {
    input: {
      ...(name ? { name } : {}),
      ...(templateId ? { templateId } : {}),
      ...(params.nodeId?.trim() ? { nodeId: params.nodeId.trim() } : {}),
      workspacePath: ws,
      ...(projectName ? { projectName } : {}),
      ...(params.attachSessionId?.trim()
        ? { attachSessionId: params.attachSessionId.trim() }
        : {}),
      ...(params.parentSessionId?.trim()
        ? { parentSessionId: params.parentSessionId.trim() }
        : {}),
      ...(params.groupId?.trim() ? { groupId: params.groupId.trim() } : {}),
      ...(params.sessionTitle?.trim()
        ? { sessionTitle: params.sessionTitle.trim() }
        : {}),
      ...(params.defaultAgent ? { defaultAgent: params.defaultAgent } : {}),
      ...(params.autoApprove !== undefined
        ? { autoApprove: params.autoApprove }
        : {}),
      ...(inputTitle ? { inputTitle } : {}),
      ...(inputDescription ? { inputDescription } : {}),
      steps: cleanedSteps,
    },
  };
}

export function canEditWorkflowRunSteps(
  run: Pick<WorkflowRun, "status"> | null | undefined
): boolean {
  if (!run) return false;
  return (
    run.status === "running" ||
    run.status === "paused" ||
    run.status === "waiting_checkpoint" ||
    run.status === "failed"
  );
}

export function getEditableStepStartIndex(
  run:
    | Pick<
        WorkflowRun,
        "waitingCurrentTurn" | "waitingTargetSessionId" | "currentStepIndex" | "steps"
      >
    | null
    | undefined
): number {
  if (!run) return 0;
  const steps = run.steps ?? [];
  if (
    run.waitingCurrentTurn ||
    !Number.isFinite(run.currentStepIndex) ||
    run.currentStepIndex < 0
  ) {
    return 0;
  }
  const cur = Math.floor(run.currentStepIndex);
  if (cur >= steps.length) {
    return steps.length;
  }
  const step = steps[cur];
  if (
    step &&
    (step.status === "pending" ||
      step.status === "failed" ||
      (step.status === "waiting" &&
        (run.waitingTargetSessionId?.trim() ?? "").length > 0))
  ) {
    return cur;
  }
  return Math.min(steps.length, cur + 1);
}

export function collectWorkflowTargetSessions(
  sessions: readonly Session[] | null | undefined,
  runs: readonly WorkflowRun[] | null | undefined,
  ctx: CollectWorkflowTargetSessionsContext = {}
): WorkflowTargetSession[] {
  if (!Array.isArray(sessions) || sessions.length === 0) return [];
  const runList = Array.isArray(runs) ? runs : [];
  const targetNorm = ctx.workspacePath
    ? normalizePathForCompare(ctx.workspacePath)
    : "";
  const hasStreamingMap = ctx.streamingTurns !== undefined;
  const excludeId = ctx.excludeSessionId?.trim() ?? "";

  const entries: Array<{
    wsMatches: boolean;
    item: WorkflowTargetSession;
  }> = [];

  for (const session of sessions) {
    if (
      (excludeId && session.id === excludeId) ||
      session.agentType !== "antigravity" ||
      session.isMultiAgent ||
      session.workspacePath.trim().length === 0
    ) {
      continue;
    }

    const inWorkflow = Boolean(getActiveWorkflowForSession(runList, session.id));
    const isRunning = session.status === "running";
    const hasLocalTurn = hasStreamingMap
      ? Boolean(ctx.streamingTurns?.[session.id])
      : false;
    const localRunning = hasLocalTurn;
    const externalRunning = !inWorkflow && !hasLocalTurn && isRunning;

    let statusHint = "Ready";
    let disabledReason: string | null = null;
    if (inWorkflow) {
      statusHint = "In workflow";
      disabledReason = "Attached to another workflow";
    } else if (externalRunning) {
      statusHint = "Running in external IDE";
      disabledReason = "Running in external IDE";
    } else if (localRunning) {
      statusHint = "Running (will wait to finish)";
    }

    const wsMatches =
      targetNorm.length > 0 &&
      normalizePathForCompare(session.workspacePath) === targetNorm;

    entries.push({
      wsMatches,
      item: {
        session,
        inWorkflow,
        externalRunning,
        localRunning,
        statusHint,
        disabledReason,
      },
    });
  }

  entries.sort((a, b) => {
    if (a.wsMatches !== b.wsMatches) {
      return a.wsMatches ? -1 : 1;
    }
    const aDisabled = a.item.disabledReason !== null;
    const bDisabled = b.item.disabledReason !== null;
    if (aDisabled !== bDisabled) {
      return aDisabled ? 1 : -1;
    }
    if (a.item.session.updatedAt !== b.item.session.updatedAt) {
      return b.item.session.updatedAt - a.item.session.updatedAt;
    }
    return a.item.session.id.localeCompare(b.item.session.id);
  });

  return entries.map((entry) => entry.item);
}

export function pickHandoffTargetSession(
  targetSessions: readonly WorkflowTargetSession[] | null | undefined,
  currentSessionId?: string | null
): WorkflowTargetSession | null {
  if (!Array.isArray(targetSessions) || targetSessions.length === 0) {
    return null;
  }
  const curId = currentSessionId?.trim() ?? "";
  return (
    targetSessions.find(
      (item) =>
        item.disabledReason === null && (!curId || item.session.id !== curId)
    ) ?? null
  );
}

export function normalizeWorkspaceForCompare(raw: string): string {
  const trimmed = raw.trim();
  if (trimmed.length > 0 && /^\/+$/.test(trimmed)) {
    return "/";
  }
  return trimmed.replace(/\/+$/, "");
}

export function toWorkflowStepSpec(step: WorkflowStepSpec): WorkflowStepSpec {
  const cleanId = step.id?.trim() ?? "";
  if (step.kind === "checkpoint") {
    return {
      ...(cleanId ? { id: cleanId } : {}),
      title: step.title ?? "",
      kind: "checkpoint",
    };
  }
  if (step.kind === "update_task_status") {
    return {
      ...(cleanId ? { id: cleanId } : {}),
      title: step.title ?? "",
      kind: "update_task_status",
      targetStatus: step.targetStatus ?? "review",
    };
  }
  const targetSessionId = step.targetSessionId?.trim() ?? "";
  return {
    ...(cleanId ? { id: cleanId } : {}),
    title: step.title ?? "",
    kind: "agent_prompt",
    sessionMode: step.sessionMode ?? "continue",
    ...(targetSessionId ? { targetSessionId } : {}),
    prompt: step.prompt ?? "",
    model: step.model ?? "",
    ...(step.hiddenContext !== undefined ? { hiddenContext: step.hiddenContext } : {}),
    ...(step.subagentId !== undefined ? { subagentId: step.subagentId } : {}),
    ...(step.agentType !== undefined ? { agentType: step.agentType } : {}),
    ...(step.attachments
      ? { attachments: step.attachments.map((att) => ({ ...att })) }
      : {}),
  };
}

export interface SaveWorkflowRunEditParams<T = WorkflowRun> {
  updateSteps: () => Promise<T>;
  updateProject: () => Promise<T>;
  workspaceChanged: boolean;
}

export async function saveWorkflowRunEdit<T = WorkflowRun>({
  updateSteps,
  updateProject,
  workspaceChanged,
}: SaveWorkflowRunEditParams<T>): Promise<T> {
  const afterSteps = await updateSteps();
  if (!workspaceChanged) {
    return afterSteps;
  }
  return await updateProject();
}

export interface SyncEditingRunStateResult {
  closeEditor: boolean;
  lockedSteps: WorkflowStepSpec[];
  editingSteps: WorkflowStepSpec[];
  lockedChanged: boolean;
  pruned: boolean;
  tailChanged: boolean;
  prependedCount: number;
}

export function syncEditingRunState(params: {
  updatedRun: WorkflowRun | null | undefined;
  prevLockedSteps: readonly WorkflowStepSpec[];
  prevEditingSteps: readonly WorkflowStepSpec[];
}): SyncEditingRunStateResult {
  const { updatedRun, prevLockedSteps, prevEditingSteps } = params;
  if (!updatedRun || !canEditWorkflowRunSteps(updatedRun)) {
    return {
      closeEditor: true,
      lockedSteps: [],
      editingSteps: [],
      lockedChanged: prevLockedSteps.length > 0,
      pruned: false,
      tailChanged: prevEditingSteps.length > 0,
      prependedCount: 0,
    };
  }

  const newStart = getEditableStepStartIndex(updatedRun);
  const nextLocked = updatedRun.steps.slice(0, newStart).map(toWorkflowStepSpec);
  const lockedChanged =
    nextLocked.length !== prevLockedSteps.length ||
    nextLocked.some(
      (step, idx) =>
        (step.id?.trim() ?? "") !== (prevLockedSteps[idx]?.id?.trim() ?? "") ||
        step.kind !== prevLockedSteps[idx]?.kind ||
        (step.title ?? "") !== (prevLockedSteps[idx]?.title ?? "")
    );

  const lockedIds = new Set(
    nextLocked
      .map((step) => step.id?.trim() ?? "")
      .filter((id) => id.length > 0)
  );
  const hadSteps = prevEditingSteps.length > 0;
  const filteredTail =
    lockedIds.size > 0
      ? prevEditingSteps.filter((step) => {
          const sid = step.id?.trim() ?? "";
          return sid.length === 0 || !lockedIds.has(sid);
        })
      : [...prevEditingSteps];
  const pruned = filteredTail.length !== prevEditingSteps.length;

  const prevLockedIds = new Set(
    prevLockedSteps
      .map((step) => step.id?.trim() ?? "")
      .filter((id) => id.length > 0)
  );
  const existingTailIds = new Set(
    filteredTail
      .map((step) => step.id?.trim() ?? "")
      .filter((id) => id.length > 0)
  );
  const unlockedSteps: WorkflowStepSpec[] = [];
  if (prevLockedIds.size > 0) {
    for (const step of updatedRun.steps.slice(newStart)) {
      const sid = step.id?.trim() ?? "";
      if (
        sid.length > 0 &&
        prevLockedIds.has(sid) &&
        !lockedIds.has(sid) &&
        !existingTailIds.has(sid)
      ) {
        unlockedSteps.push(toWorkflowStepSpec(step));
      }
    }
  }

  const nextTail =
    unlockedSteps.length > 0
      ? [...unlockedSteps, ...filteredTail]
      : filteredTail;
  const tailChanged = pruned || unlockedSteps.length > 0;
  const closeEditor = hadSteps && pruned && nextTail.length === 0;

  return {
    closeEditor,
    lockedSteps: nextLocked,
    editingSteps: nextTail,
    lockedChanged,
    pruned,
    tailChanged,
    prependedCount: unlockedSteps.length,
  };
}

export function reconcileEditingRunTransition(params: {
  updatedRun: WorkflowRun | null | undefined;
  prevLockedSteps: readonly WorkflowStepSpec[];
  prevEditingSteps: readonly WorkflowStepSpec[];
  editError: string | null;
}): SyncEditingRunStateResult & { promotedActionError: string | null } {
  const synced = syncEditingRunState({
    updatedRun: params.updatedRun,
    prevLockedSteps: params.prevLockedSteps,
    prevEditingSteps: params.prevEditingSteps,
  });
  return {
    ...synced,
    promotedActionError: synced.closeEditor ? params.editError : null,
  };
}
