import {
  countUnicodeChars,
  MAX_WORKFLOW_NAME_CHARS,
  MAX_WORKFLOW_STEP_TITLE_CHARS,
  type CheckpointDecisionAction,
  type CheckpointDecisionInput,
  type Project,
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

export type WorkflowTab = "runs" | "templates";
export type WorkflowRunFilter = "active" | "all";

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
  const tab: WorkflowTab = rawTab === "templates" ? "templates" : "runs";
  const rawRun = (params.get("run") ?? "").trim();
  const runId = rawRun.length > 0 ? rawRun : null;

  return { isWorkflows: true, tab, runId };
}

export function hashForWorkflows(opts?: {
  tab?: WorkflowTab;
  runId?: string | null;
}): string {
  const tab: WorkflowTab = opts?.tab === "templates" ? "templates" : "runs";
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
      return "Đang chạy";
    case "waiting_checkpoint":
      return "Chờ duyệt";
    case "paused":
      return "Tạm dừng";
    case "completed":
      return "Hoàn tất";
    case "failed":
      return "Lỗi";
    case "cancelled":
      return "Đã hủy";
  }
}

export function workflowStepStatusLabel(status: WorkflowStepStatus): string {
  switch (status) {
    case "pending":
      return "Chờ chạy";
    case "running":
      return "Đang chạy";
    case "waiting":
      return "Đang chờ";
    case "completed":
      return "Hoàn tất";
    case "failed":
      return "Lỗi";
    case "skipped":
      return "Bỏ qua";
  }
}

export function workflowSessionModeLabel(
  mode?: WorkflowSessionMode | string | null
): string {
  switch (mode) {
    case "new":
      return "Phiên mới";
    case "new_sub":
      return "Phiên con";
    case "existing":
      return "Phiên chỉ định";
    case "continue":
    default:
      return "Tiếp tục phiên";
  }
}

export function workflowStepKindLabel(
  step: Pick<WorkflowStepSpec, "kind" | "sessionMode" | "targetStatus">
): string {
  if (step.kind === "checkpoint") return "Checkpoint";
  if (step.kind === "update_task_status") {
    const target = step.targetStatus?.trim();
    return target ? `Task → ${target}` : "Cập nhật Task";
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
        ? "Chờ duyệt"
        : step.kind === "update_task_status"
          ? "Cập nhật Task"
          : workflowSessionModeLabel(step.sessionMode ?? "continue");
  return `Bước ${stepNum}: ${base}`;
}

export function workflowRunProgressLabel(
  run: Pick<WorkflowRun, "status" | "waitingCurrentTurn" | "currentStepIndex" | "steps">
): string {
  const total = run.steps?.length ?? 0;
  if (run.waitingCurrentTurn) {
    return `Chờ lượt hiện tại (${total} bước)`;
  }
  if (total === 0) {
    return "0 bước";
  }
  if (run.status === "completed") {
    return `Hoàn tất ${total}/${total}`;
  }
  const safeIdx = Number.isFinite(run.currentStepIndex)
    ? Math.max(0, Math.floor(run.currentStepIndex))
    : 0;
  return `Bước ${Math.min(safeIdx + 1, total)}/${total}`;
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
  kind: WorkflowStepKind = "agent_prompt"
): WorkflowStepSpec {
  if (kind === "checkpoint") {
    return {
      id: "",
      title: "Chờ duyệt",
      kind: "checkpoint",
    };
  }
  return {
    id: "",
    title: "",
    kind: "agent_prompt",
    sessionMode: "continue",
    prompt: "",
    model: "",
  };
}

export function sanitizeStepsForTemplate(
  steps: readonly WorkflowStepSpec[] | null | undefined
): WorkflowStepSpec[] {
  if (!Array.isArray(steps) || steps.length === 0) {
    return [makeDefaultStepSpec("agent_prompt")];
  }
  return steps.map((step) => {
    if (step.kind === "checkpoint") {
      return {
        id: step.id ?? "",
        title: step.title ?? "",
        kind: "checkpoint",
      };
    }
    if (step.kind === "update_task_status") {
      return {
        id: step.id ?? "",
        title: step.title ?? "",
        kind: "update_task_status",
        targetStatus: step.targetStatus ?? "review",
      };
    }
    const mode: WorkflowSessionMode =
      step.sessionMode === "new" || step.sessionMode === "new_sub"
        ? step.sessionMode
        : "continue";
    return {
      id: step.id ?? "",
      title: step.title ?? "",
      kind: "agent_prompt",
      sessionMode: mode,
      prompt: step.prompt ?? "",
      model: step.model ?? "",
      hiddenContext: step.hiddenContext,
      subagentId: step.subagentId,
      attachments: step.attachments,
    };
  });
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
    ...(step.attachments && step.attachments.length > 0
      ? { attachments: step.attachments }
      : {}),
  };
}

export function validateWorkflowSteps(
  steps: readonly WorkflowStepSpec[] | null | undefined,
  isTemplate: boolean
): string | null {
  if (!Array.isArray(steps) || steps.length === 0) {
    return "Workflow cần có ít nhất 1 bước.";
  }
  for (let i = 0; i < steps.length; i += 1) {
    const step = steps[i];
    const num = i + 1;
    const title = step.title ?? "";
    const prompt = step.prompt ?? "";
    if (title.includes("\0") || prompt.includes("\0")) {
      return `Bước ${num} chứa ký tự rỗng (NUL) không hợp lệ.`;
    }
    if (countUnicodeChars(title.trim()) > MAX_WORKFLOW_STEP_TITLE_CHARS) {
      return `Tiêu đề Bước ${num} tối đa ${MAX_WORKFLOW_STEP_TITLE_CHARS} ký tự.`;
    }
    if (step.kind === "agent_prompt") {
      if (prompt.trim().length === 0) {
        return `Bước ${num} (Agent) cần có nội dung prompt.`;
      }
      if (isTemplate && step.sessionMode === "existing") {
        return `Bước ${num} không thể dùng chế độ 'existing' trong template tái sử dụng.`;
      }
      if (
        !isTemplate &&
        step.sessionMode === "existing" &&
        !(step.targetSessionId?.trim())
      ) {
        return `Bước ${num} cần chọn phiên đích.`;
      }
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
    return { error: "Tên template không được để trống." };
  }
  if (
    cleanName.includes("\0") ||
    (params.description ?? "").includes("\0") ||
    (params.defaultProjectName ?? "").includes("\0")
  ) {
    return { error: "Nội dung template không được chứa ký tự rỗng (NUL)." };
  }
  if (countUnicodeChars(cleanName) > MAX_WORKFLOW_NAME_CHARS) {
    return {
      error: `Tên template tối đa ${MAX_WORKFLOW_NAME_CHARS} ký tự.`,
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
    return { error: "Vui lòng chọn dự án (workspace) để chạy workflow." };
  }
  const cleanName = params.name?.trim() ?? "";
  if (
    cleanName.includes("\0") ||
    (params.sessionTitle ?? "").includes("\0") ||
    (params.inputTitle ?? "").includes("\0") ||
    (params.inputDescription ?? "").includes("\0")
  ) {
    return { error: "Dữ liệu đầu vào workflow không được chứa ký tự rỗng (NUL)." };
  }
  if (countUnicodeChars(cleanName) > MAX_WORKFLOW_NAME_CHARS) {
    return {
      error: `Tên workflow run tối đa ${MAX_WORKFLOW_NAME_CHARS} ký tự.`,
    };
  }

  let templateId: string | undefined;
  let steps: WorkflowStepSpec[] | undefined;

  if (params.mode === "template") {
    const tid = params.templateId?.trim() ?? "";
    if (!tid) {
      return { error: "Vui lòng chọn template workflow." };
    }
    if (!params.templates.some((tpl) => tpl.id === tid)) {
      return { error: "Template workflow đã chọn không còn tồn tại." };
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
