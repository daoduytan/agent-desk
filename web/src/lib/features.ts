import { ApiError, ApiRequestError } from "../api.ts";
import {
  MAX_FEATURE_TITLE_CHARS,
  MAX_TASK_TITLE_CHARS,
  countUnicodeChars,
  normalizePathForCompare,
  type AgentType,
  type FeatureAdvanceMode,
  type FeatureStatus,
  type FeatureTask,
  type FeatureTaskStatus,
  type FeatureView,
  type WorkflowRunStatus,
  type WorkflowTemplate,
} from "../types.ts";

export { MAX_FEATURE_TITLE_CHARS, MAX_TASK_TITLE_CHARS };

export type FeatureStatusFilter = "all" | "active" | "draft" | "done";

export interface ParsedFeatureRoute {
  isFeatures: boolean;
  featureId: string | null;
}

export interface FeatureBadgeCounts {
  activeCount: number;
  waitingConfirmCount: number;
}

export interface FeatureBannerEntry {
  featureId: string;
  title: string;
  status: FeatureStatus;
  projectName: string;
  currentTaskTitle: string | null;
  doneTasks: number;
  totalTasks: number;
  percent: number;
  activeRunId: string;
  latestSessionId: string | null;
  canConfirm: boolean;
  canPause: boolean;
  canResume: boolean;
  updatedAt: number;
}

export interface FeatureFilterOptions {
  projectWorkspacePath?: string | null;
  statusFilter?: FeatureStatusFilter;
}

export interface NewFeatureDraftInput {
  workspacePath: string;
  projectName?: string;
  title?: string;
  requirement: string;
  defaultModel?: string;
}

export interface TaskDraftInput {
  title: string;
  description?: string;
  model?: string;
}

function isActiveWorkflowRunStatus(
  status: WorkflowRunStatus | null | undefined
): boolean {
  return (
    status === "running" ||
    status === "waiting_checkpoint" ||
    status === "paused"
  );
}

function bannerPriority(status: FeatureStatus): number {
  switch (status) {
    case "waiting_confirm":
      return 3;
    case "running":
      return 2;
    case "paused":
      return 1;
    default:
      return 0;
  }
}

function resolveBannerSessionId(view: FeatureView): string | null {
  const curId = view.progress.currentTaskId?.trim() ?? "";
  if (curId.length > 0) {
    const current = view.tasks.find((task) => task.id === curId);
    const sid = current?.latestSessionId?.trim() ?? "";
    if (sid.length > 0) return sid;
  }

  let bestSid = "";
  let bestUpdatedAt = Number.NEGATIVE_INFINITY;
  for (const task of view.tasks) {
    const sid = task.latestSessionId?.trim() ?? "";
    if (sid.length > 0 && task.updatedAt >= bestUpdatedAt) {
      bestUpdatedAt = task.updatedAt;
      bestSid = sid;
    }
  }
  if (bestSid.length > 0) return bestSid;

  const planSid = view.planningSessionId?.trim() ?? "";
  return planSid.length > 0 ? planSid : null;
}

export function parseFeatureRouteFromHash(hash: string): ParsedFeatureRoute {
  const trimmed = hash.trim();
  if (!trimmed.startsWith("#") && !trimmed.startsWith("/#")) {
    return { isFeatures: false, featureId: null };
  }
  const cleaned = trimmed.replace(/^\/?#/, "");
  const qIndex = cleaned.indexOf("?");
  const rawPath = qIndex >= 0 ? cleaned.slice(0, qIndex) : cleaned;
  const rawQuery = qIndex >= 0 ? cleaned.slice(qIndex + 1) : "";

  if (rawPath !== "/features" && rawPath !== "/features/") {
    return { isFeatures: false, featureId: null };
  }

  const params = new URLSearchParams(rawQuery);
  const rawFeature = (params.get("feature") ?? "").trim();
  return {
    isFeatures: true,
    featureId: rawFeature.length > 0 ? rawFeature : null,
  };
}

export function hashForFeatures(featureId?: string | null): string {
  const clean = (featureId ?? "").trim();
  if (!clean) return "#/features";
  return `#/features?feature=${encodeURIComponent(clean)}`;
}

export function isActiveFeatureStatus(status: FeatureStatus): boolean {
  return (
    status === "planning" ||
    status === "waiting_confirm" ||
    status === "running" ||
    status === "paused"
  );
}

function compareFeaturesForList(a: FeatureView, b: FeatureView): number {
  const aActive = isActiveFeatureStatus(a.progress.status) ? 1 : 0;
  const bActive = isActiveFeatureStatus(b.progress.status) ? 1 : 0;
  if (bActive !== aActive) return bActive - aActive;
  if (b.updatedAt !== a.updatedAt) return b.updatedAt - a.updatedAt;
  if (a.id < b.id) return -1;
  if (a.id > b.id) return 1;
  return 0;
}

export function upsertFeatureInList(
  features: readonly FeatureView[],
  next: FeatureView
): FeatureView[] {
  const index = features.findIndex((item) => item.id === next.id);
  const merged =
    index >= 0
      ? features.map((item, i) => (i === index ? next : item))
      : [...features, next];
  return merged.sort(compareFeaturesForList);
}

export function removeFeatureFromList(
  features: readonly FeatureView[],
  id: string
): FeatureView[] {
  return features.filter((item) => item.id !== id);
}

export function computeFeatureBadgeCounts(
  features: readonly FeatureView[] | null | undefined
): FeatureBadgeCounts {
  if (!Array.isArray(features) || features.length === 0) {
    return { activeCount: 0, waitingConfirmCount: 0 };
  }

  let activeCount = 0;
  let waitingConfirmCount = 0;
  for (const feature of features) {
    const status = feature.progress.status;
    if (isActiveFeatureStatus(status)) activeCount += 1;
    if (status === "waiting_confirm") waitingConfirmCount += 1;
  }
  return { activeCount, waitingConfirmCount };
}

/**
 * Projects active execution features (`waiting_confirm`, `running`, `paused`)
 * into sorted banner rows, excluding `planning` (spec §7.1 parity).
 */
export function activeFeatureBanners(
  features: readonly FeatureView[] | null | undefined
): FeatureBannerEntry[] {
  if (!Array.isArray(features) || features.length === 0) {
    return [];
  }

  const entries: Array<{ priority: number; entry: FeatureBannerEntry }> = [];
  for (const view of features) {
    const status = view.progress.status;
    const priority = bannerPriority(status);
    if (priority === 0) continue;

    const activeRunId = (view.activeRunId ?? "").trim();
    const hasRun = activeRunId.length > 0;
    entries.push({
      priority,
      entry: {
        featureId: view.id,
        title: view.title,
        status,
        projectName: view.projectName,
        currentTaskTitle: view.progress.currentTaskTitle ?? null,
        doneTasks: view.progress.doneTasks,
        totalTasks: view.progress.totalTasks,
        percent: view.progress.percent,
        activeRunId,
        latestSessionId: resolveBannerSessionId(view),
        canConfirm:
          status === "waiting_confirm" &&
          (hasRun || view.progress.reviewTasks > 0),
        canPause: status === "running" && hasRun,
        canResume: status === "paused" && hasRun,
        updatedAt: view.updatedAt,
      },
    });
  }

  entries.sort(
    (a, b) =>
      b.priority - a.priority ||
      b.entry.updatedAt - a.entry.updatedAt ||
      a.entry.featureId.localeCompare(b.entry.featureId)
  );
  return entries.map((item) => item.entry);
}

function matchesStatusFilter(
  status: FeatureStatus,
  filter: FeatureStatusFilter
): boolean {
  switch (filter) {
    case "all":
      return true;
    case "active":
      return isActiveFeatureStatus(status);
    case "draft":
      return status === "draft" || status === "plan_failed";
    case "done":
      return status === "done";
  }
}

export function filterFeatures(
  features: readonly FeatureView[] | null | undefined,
  options?: FeatureFilterOptions
): FeatureView[] {
  if (!Array.isArray(features) || features.length === 0) {
    return [];
  }

  const statusFilter: FeatureStatusFilter = options?.statusFilter ?? "all";
  const targetWorkspace = normalizePathForCompare(
    options?.projectWorkspacePath ?? ""
  );

  return features.filter((view) => {
    if (!matchesStatusFilter(view.progress.status, statusFilter)) {
      return false;
    }
    if (targetWorkspace.length > 0) {
      return normalizePathForCompare(view.workspacePath) === targetWorkspace;
    }
    return true;
  });
}

/**
 * Selects the single `review` task owning the checkpoint confirmation card.
 * Returns `null` unless the feature has an active run waiting at a checkpoint.
 */
export function activeCheckpointReviewTaskId(
  feature: FeatureView | null | undefined
): string | null {
  if (!feature) return null;
  if (
    !(feature.activeRunId ?? "").trim() ||
    feature.progress.activeRunStatus !== "waiting_checkpoint"
  ) {
    return null;
  }

  const curId = feature.progress.currentTaskId?.trim() ?? "";
  if (
    curId.length > 0 &&
    feature.tasks.some((task) => task.id === curId && task.status === "review")
  ) {
    return curId;
  }

  return feature.tasks.find((task) => task.status === "review")?.id ?? null;
}

export function canRunTaskRow(
  busy: boolean,
  isRunBusy: boolean,
  status: FeatureTaskStatus
): boolean {
  return (
    !busy &&
    !isRunBusy &&
    status !== "doing" &&
    status !== "done" &&
    status !== "draft"
  );
}

export function canEditTaskStatusRow(
  busy: boolean,
  isCheckpointTask: boolean
): boolean {
  return !busy && !isCheckpointTask;
}

/** Never returns `true` for a stale `planningRunId` once status left `planning`. */
export function canCancelFeature(
  feature: FeatureView | null | undefined
): boolean {
  if (!feature) return false;
  if (feature.progress.status === "planning") return true;
  return (
    (feature.activeRunId ?? "").trim().length > 0 &&
    isActiveWorkflowRunStatus(feature.progress.activeRunStatus)
  );
}

export function canPauseFeature(
  feature: FeatureView | null | undefined
): boolean {
  return Boolean(
    feature &&
      (feature.activeRunId ?? "").trim().length > 0 &&
      feature.progress.activeRunStatus === "running"
  );
}

export function canResumeFeature(
  feature: FeatureView | null | undefined
): boolean {
  return Boolean(
    feature &&
      (feature.activeRunId ?? "").trim().length > 0 &&
      feature.progress.activeRunStatus === "paused"
  );
}

export function validateNewFeatureDraft(
  draft: NewFeatureDraftInput
): string | null {
  const workspacePath = draft.workspacePath ?? "";
  const projectName = draft.projectName ?? "";
  const title = draft.title ?? "";
  const requirement = draft.requirement ?? "";
  const defaultModel = draft.defaultModel ?? "";

  if (
    workspacePath.includes("\0") ||
    projectName.includes("\0") ||
    title.includes("\0") ||
    requirement.includes("\0") ||
    defaultModel.includes("\0")
  ) {
    return "Fields must not contain NUL characters.";
  }
  if (!normalizePathForCompare(workspacePath)) {
    return "Please select a project.";
  }
  if (!requirement.trim()) {
    return "Please enter a requirement for the Feature.";
  }
  if (countUnicodeChars(title.trim()) > MAX_FEATURE_TITLE_CHARS) {
    return `Feature title must be at most ${MAX_FEATURE_TITLE_CHARS} characters.`;
  }
  return null;
}

export function validateTaskDraft(draft: TaskDraftInput): string | null {
  const title = draft.title ?? "";
  const description = draft.description ?? "";
  const model = draft.model ?? "";

  if (title.includes("\0") || description.includes("\0") || model.includes("\0")) {
    return "Task fields must not contain NUL characters.";
  }
  const trimmedTitle = title.trim();
  if (!trimmedTitle) {
    return "Task title cannot be empty.";
  }
  if (countUnicodeChars(trimmedTitle) > MAX_TASK_TITLE_CHARS) {
    return `Task title must be at most ${MAX_TASK_TITLE_CHARS} characters.`;
  }
  return null;
}

export function computeReorderedTaskIds(
  tasks: readonly Pick<FeatureTask, "id">[],
  taskId: string,
  direction: "up" | "down"
): string[] | null {
  const index = tasks.findIndex((task) => task.id === taskId);
  if (index < 0) return null;

  const target = direction === "up" ? index - 1 : index + 1;
  if (target < 0 || target >= tasks.length) return null;

  const next = tasks.map((task) => task.id);
  const moved = next[index];
  next[index] = next[target];
  next[target] = moved;
  return next;
}

export function featureStatusLabel(status: FeatureStatus): string {
  switch (status) {
    case "planning":
      return "Analyzing";
    case "plan_failed":
      return "Analysis failed";
    case "draft":
      return "Draft";
    case "waiting_confirm":
      return "Awaiting confirmation";
    case "running":
      return "Running";
    case "paused":
      return "Paused";
    case "done":
      return "Complete";
    case "ready":
      return "Ready";
  }
}

export function featureTaskStatusLabel(status: FeatureTaskStatus): string {
  switch (status) {
    case "draft":
      return "Draft";
    case "todo":
      return "To do";
    case "reopen":
      return "Reopened";
    case "doing":
      return "In progress";
    case "review":
      return "In review";
    case "done":
      return "Done";
    case "failed":
      return "Failed";
  }
}

export function featureAdvanceModeLabel(mode: FeatureAdvanceMode): string {
  switch (mode) {
    case "auto":
      return "Auto";
    case "confirm":
      return "Confirm first";
  }
}

// --- Hybrid Orchestration Wave 2 types & API helpers ---

export type AutonomyLevel = "conservative" | "bounded" | "high";

export type FailurePolicy = "continue_independent" | "fail_fast";

export type SupervisorEventKind =
  | "retry"
  | "fallback_agent"
  | "inject_fix_step"
  | "auto_resolve_conflict"
  | "pause_for_user";

export interface ExecutionPolicy {
  autonomyLevel: AutonomyLevel;
  failurePolicy: FailurePolicy;
  maxConcurrency: number;
  maxRetriesPerStep: number;
  maxFixSteps: number;
  fallbackAgents?: AgentType[];
  allowAutoResolveMinorConflicts: boolean;
  evaluateCommands?: string[];
  enableAiReview: boolean;
}

export interface SupervisorEvent {
  id: string;
  stepId?: string;
  kind: SupervisorEventKind;
  message?: string;
  createdAt: number;
}

export interface FeatureTaskWithDag extends FeatureTask {
  dependsOn?: string[];
  fallbackAgents?: AgentType[];
  worktreeBranch?: string;
}

export interface FeatureDetailResponse extends FeatureView {
  templateId?: string;
  featureBranch?: string;
  baseBranch?: string;
  executionPolicy?: ExecutionPolicy;
  tasks: FeatureTaskWithDag[];
  waves: number[][];
  dirtyWarning?: string | null;
  supervisorEvents: SupervisorEvent[];
  evaluationReport: string;
}

export interface WorkflowTemplateWithPolicy extends WorkflowTemplate {
  executionPolicy?: ExecutionPolicy;
}

export interface MergeConflictSummary {
  files: string[];
  hasBinary: boolean;
  hasDeleteModify: boolean;
  isMinor: boolean;
}

export interface MergeFeatureResponse {
  merged: boolean;
  feature: FeatureDetailResponse;
}

export interface UpdateTaskDagInput {
  dependsOn: string[];
  fallbackAgents?: AgentType[];
}

export class FeatureMergeConflictError extends ApiError {
  readonly conflict?: MergeConflictSummary;

  constructor(
    message: string,
    code?: string,
    conflict?: MergeConflictSummary
  ) {
    super(409, message, code);
    this.name = "FeatureMergeConflictError";
    this.conflict = conflict;
  }
}

export const AUTONOMY_LEVEL_OPTIONS: ReadonlyArray<{
  value: AutonomyLevel;
  shortLabel: string;
  label: string;
  description: string;
}> = [
  {
    value: "conservative",
    shortLabel: "Level 1",
    label: "Level 1 · Cautious",
    description: "Ask the user before retrying, switching agents, or applying automatic fixes.",
  },
  {
    value: "bounded",
    shortLabel: "Level 2",
    label: "Level 2 · Balanced",
    description: "Auto-retry/fallback within configured limits and pause if thresholds are exceeded.",
  },
  {
    value: "high",
    shortLabel: "Level 3",
    label: "Level 3 · Autonomous",
    description: "Auto-retry, fall back to another agent, insert fix steps, and resolve minor conflicts.",
  },
];

export const DEFAULT_EXECUTION_POLICY: ExecutionPolicy = {
  autonomyLevel: "bounded",
  failurePolicy: "continue_independent",
  maxConcurrency: 3,
  maxRetriesPerStep: 2,
  maxFixSteps: 2,
  fallbackAgents: [],
  allowAutoResolveMinorConflicts: true,
  evaluateCommands: [],
  enableAiReview: true,
};

export function normalizeExecutionPolicy(
  policy?: Partial<ExecutionPolicy> | null
): ExecutionPolicy {
  const rawConcurrency =
    typeof policy?.maxConcurrency === "number" &&
    Number.isFinite(policy.maxConcurrency)
      ? Math.trunc(policy.maxConcurrency)
      : DEFAULT_EXECUTION_POLICY.maxConcurrency;
  const maxConcurrency = Math.min(6, Math.max(1, rawConcurrency));

  const autonomyLevel: AutonomyLevel =
    policy?.autonomyLevel === "conservative" ||
    policy?.autonomyLevel === "bounded" ||
    policy?.autonomyLevel === "high"
      ? policy.autonomyLevel
      : DEFAULT_EXECUTION_POLICY.autonomyLevel;

  const failurePolicy: FailurePolicy =
    policy?.failurePolicy === "fail_fast" ||
    policy?.failurePolicy === "continue_independent"
      ? policy.failurePolicy
      : DEFAULT_EXECUTION_POLICY.failurePolicy;

  return {
    autonomyLevel,
    failurePolicy,
    maxConcurrency,
    maxRetriesPerStep:
      typeof policy?.maxRetriesPerStep === "number" &&
      Number.isFinite(policy.maxRetriesPerStep) &&
      policy.maxRetriesPerStep >= 0
        ? Math.trunc(policy.maxRetriesPerStep)
        : DEFAULT_EXECUTION_POLICY.maxRetriesPerStep,
    maxFixSteps:
      typeof policy?.maxFixSteps === "number" &&
      Number.isFinite(policy.maxFixSteps) &&
      policy.maxFixSteps >= 0
        ? Math.trunc(policy.maxFixSteps)
        : DEFAULT_EXECUTION_POLICY.maxFixSteps,
    fallbackAgents: Array.isArray(policy?.fallbackAgents)
      ? [...policy.fallbackAgents]
      : [],
    allowAutoResolveMinorConflicts:
      typeof policy?.allowAutoResolveMinorConflicts === "boolean"
        ? policy.allowAutoResolveMinorConflicts
        : DEFAULT_EXECUTION_POLICY.allowAutoResolveMinorConflicts,
    evaluateCommands: Array.isArray(policy?.evaluateCommands)
      ? [...policy.evaluateCommands]
      : [],
    enableAiReview:
      typeof policy?.enableAiReview === "boolean"
        ? policy.enableAiReview
        : DEFAULT_EXECUTION_POLICY.enableAiReview,
  };
}

export function isDefaultExecutionPolicy(
  policy?: Partial<ExecutionPolicy> | null
): boolean {
  const n = normalizeExecutionPolicy(policy);
  return (
    n.autonomyLevel === DEFAULT_EXECUTION_POLICY.autonomyLevel &&
    n.failurePolicy === DEFAULT_EXECUTION_POLICY.failurePolicy &&
    n.maxConcurrency === DEFAULT_EXECUTION_POLICY.maxConcurrency &&
    n.maxRetriesPerStep === DEFAULT_EXECUTION_POLICY.maxRetriesPerStep &&
    n.maxFixSteps === DEFAULT_EXECUTION_POLICY.maxFixSteps &&
    (n.fallbackAgents?.length ?? 0) === 0 &&
    n.allowAutoResolveMinorConflicts ===
      DEFAULT_EXECUTION_POLICY.allowAutoResolveMinorConflicts &&
    (n.evaluateCommands?.length ?? 0) === 0 &&
    n.enableAiReview === DEFAULT_EXECUTION_POLICY.enableAiReview
  );
}

export function autonomyLevelLabel(level: AutonomyLevel): string {
  switch (level) {
    case "conservative":
      return "Level 1 · Cautious";
    case "bounded":
      return "Level 2 · Balanced";
    case "high":
      return "Level 3 · Autonomous";
  }
}

export function autonomyLevelDescription(level: AutonomyLevel): string {
  return (
    AUTONOMY_LEVEL_OPTIONS.find((opt) => opt.value === level)?.description ?? ""
  );
}

export function failurePolicyLabel(policy: FailurePolicy): string {
  switch (policy) {
    case "continue_independent":
      return "Continue independent branches";
    case "fail_fast":
      return "Stop on error";
  }
}

export function supervisorEventKindLabel(kind: SupervisorEventKind): string {
  switch (kind) {
    case "retry":
      return "Retry";
    case "fallback_agent":
      return "Switch agent";
    case "inject_fix_step":
      return "Add fix step";
    case "auto_resolve_conflict":
      return "Resolve conflict";
    case "pause_for_user":
      return "Wait for user";
  }
}

export function computeFallbackWaves(
  tasks: readonly FeatureTaskWithDag[]
): number[][] {
  if (tasks.length === 0) return [];
  const indexById = new Map<string, number>();
  for (let i = 0; i < tasks.length; i += 1) {
    indexById.set(tasks[i].id, i);
  }

  const indegree = new Array<number>(tasks.length).fill(0);
  const dependents: number[][] = Array.from({ length: tasks.length }, () => []);

  for (let i = 0; i < tasks.length; i += 1) {
    const seenDeps = new Set<number>();
    for (const rawDep of tasks[i].dependsOn ?? []) {
      const depIdx = indexById.get(rawDep.trim());
      if (depIdx === undefined || depIdx === i || seenDeps.has(depIdx)) {
        continue;
      }
      seenDeps.add(depIdx);
      indegree[i] += 1;
      dependents[depIdx].push(i);
    }
  }

  const waves: number[][] = [];
  let remaining = tasks.length;
  let frontier: number[] = [];
  for (let i = 0; i < tasks.length; i += 1) {
    if (indegree[i] === 0) frontier.push(i);
  }

  while (frontier.length > 0) {
    waves.push(frontier);
    remaining -= frontier.length;
    const next: number[] = [];
    for (const idx of frontier) {
      for (const dep of dependents[idx]) {
        indegree[dep] -= 1;
        if (indegree[dep] === 0) next.push(dep);
      }
    }
    next.sort((a, b) => a - b);
    frontier = next;
  }

  if (remaining > 0) {
    return tasks.map((_, idx) => [idx]);
  }
  return waves;
}

export function resolveFeatureWaves(
  tasks: readonly FeatureTaskWithDag[],
  serverWaves?: readonly (readonly number[])[] | null
): number[][] {
  if (tasks.length === 0) return [];
  if (Array.isArray(serverWaves) && serverWaves.length > 0) {
    const seen = new Set<number>();
    const normalized: number[][] = [];
    let valid = true;
    for (const wave of serverWaves) {
      if (!Array.isArray(wave) || wave.length === 0) {
        valid = false;
        break;
      }
      const nextWave: number[] = [];
      for (const idx of wave) {
        if (
          typeof idx !== "number" ||
          !Number.isInteger(idx) ||
          idx < 0 ||
          idx >= tasks.length ||
          seen.has(idx)
        ) {
          valid = false;
          break;
        }
        seen.add(idx);
        nextWave.push(idx);
      }
      if (!valid) break;
      normalized.push(nextWave);
    }
    if (valid && seen.size === tasks.length) {
      return normalized;
    }
  }
  return computeFallbackWaves(tasks);
}

async function requestFeatureJson<T>(
  path: string,
  init?: RequestInit
): Promise<T> {
  const headers = new Headers(init?.headers);
  headers.set("ngrok-skip-browser-warning", "true");
  if (
    init?.body &&
    !(init.body instanceof FormData) &&
    !headers.has("Content-Type")
  ) {
    headers.set("Content-Type", "application/json");
  }

  const res = await fetch(path, {
    ...init,
    credentials: "same-origin",
    headers,
  });

  if (!res.ok) {
    let message = `HTTP ${res.status}`;
    let code: string | undefined;
    try {
      const parsed = (await res.json()) as {
        error?: unknown;
        code?: unknown;
      };
      if (typeof parsed.error === "string" && parsed.error.trim().length > 0) {
        message = parsed.error.trim();
      }
      if (typeof parsed.code === "string" && parsed.code.trim().length > 0) {
        code = parsed.code.trim();
      }
    } catch {
      // Ignore non-JSON error bodies.
    }
    throw new ApiRequestError(res.status, message, code);
  }

  return (await res.json()) as T;
}

export function getFeatureDetail(id: string): Promise<FeatureDetailResponse> {
  return requestFeatureJson<FeatureDetailResponse>(
    `/api/features/${encodeURIComponent(id)}`
  );
}

export function updateFeaturePolicy(
  id: string,
  policy: ExecutionPolicy
): Promise<FeatureDetailResponse> {
  return requestFeatureJson<FeatureDetailResponse>(
    `/api/features/${encodeURIComponent(id)}/policy`,
    {
      method: "PUT",
      body: JSON.stringify(normalizeExecutionPolicy(policy)),
    }
  );
}

export function updateFeatureTaskDag(
  id: string,
  taskId: string,
  input: UpdateTaskDagInput
): Promise<FeatureDetailResponse> {
  return requestFeatureJson<FeatureDetailResponse>(
    `/api/features/${encodeURIComponent(id)}/tasks/${encodeURIComponent(taskId)}/dag`,
    {
      method: "PUT",
      body: JSON.stringify({
        dependsOn: input.dependsOn,
        fallbackAgents: input.fallbackAgents ?? [],
      }),
    }
  );
}

export function exportFeatureTemplate(
  id: string,
  name: string
): Promise<WorkflowTemplateWithPolicy> {
  return requestFeatureJson<WorkflowTemplateWithPolicy>(
    `/api/features/${encodeURIComponent(id)}/export-template`,
    {
      method: "POST",
      body: JSON.stringify({ name }),
    }
  );
}

export interface FeatureAggregateDiff {
  baseBranch: string;
  featureBranch: string;
  diff: string;
  fileCount: number;
  additions: number;
  deletions: number;
}

export async function getFeatureDiff(
  id: string
): Promise<FeatureAggregateDiff> {
  return requestFeatureJson<FeatureAggregateDiff>(
    `/api/features/${encodeURIComponent(id)}/diff`
  );
}

export async function mergeFeatureBranch(
  id: string
): Promise<MergeFeatureResponse> {
  const headers = new Headers({
    "Content-Type": "application/json",
    "ngrok-skip-browser-warning": "true",
  });
  const res = await fetch(
    `/api/features/${encodeURIComponent(id)}/merge`,
    {
      method: "POST",
      credentials: "same-origin",
      headers,
      body: JSON.stringify({}),
    }
  );

  if (res.status === 409) {
    let message = "Merge conflict";
    let code: string | undefined;
    let conflict: MergeConflictSummary | undefined;
    try {
      const parsed = (await res.json()) as {
        error?: unknown;
        code?: unknown;
        conflict?: {
          files?: unknown;
          hasBinary?: unknown;
          hasDeleteModify?: unknown;
          isMinor?: unknown;
        };
      };
      if (typeof parsed.error === "string" && parsed.error.trim().length > 0) {
        message = parsed.error.trim();
      }
      if (typeof parsed.code === "string" && parsed.code.trim().length > 0) {
        code = parsed.code.trim();
      }
      if (parsed.conflict && typeof parsed.conflict === "object") {
        conflict = {
          files: Array.isArray(parsed.conflict.files)
            ? parsed.conflict.files.filter(
                (item): item is string => typeof item === "string"
              )
            : [],
          hasBinary: Boolean(parsed.conflict.hasBinary),
          hasDeleteModify: Boolean(parsed.conflict.hasDeleteModify),
          isMinor: Boolean(parsed.conflict.isMinor),
        };
      }
    } catch {
      // Ignore malformed JSON body.
    }
    if (conflict) {
      throw new FeatureMergeConflictError(message, code, conflict);
    }
    throw new ApiRequestError(res.status, message, code);
  }

  if (!res.ok) {
    let message = `HTTP ${res.status}`;
    let code: string | undefined;
    try {
      const parsed = (await res.json()) as {
        error?: unknown;
        code?: unknown;
      };
      if (typeof parsed.error === "string" && parsed.error.trim().length > 0) {
        message = parsed.error.trim();
      }
      if (typeof parsed.code === "string" && parsed.code.trim().length > 0) {
        code = parsed.code.trim();
      }
    } catch {
      // Ignore non-JSON error bodies.
    }
    throw new ApiRequestError(res.status, message, code);
  }

  return (await res.json()) as MergeFeatureResponse;
}

export async function resolveFeatureMergeConflict(
  featureId: string,
  conflict: MergeConflictSummary
): Promise<{ sessionId: string }> {
  const res = await fetch(
    `/api/features/${encodeURIComponent(featureId)}/merge/resolve`,
    {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        files: conflict.files,
        hasBinary: conflict.hasBinary,
        hasDeleteModify: conflict.hasDeleteModify,
      }),
    }
  );

  if (!res.ok) {
    let message = `HTTP ${res.status}`;
    let code: string | undefined;
    try {
      const parsed = (await res.json()) as {
        error?: unknown;
        code?: unknown;
      };
      if (typeof parsed.error === "string" && parsed.error.trim().length > 0) {
        message = parsed.error.trim();
      }
      if (typeof parsed.code === "string" && parsed.code.trim().length > 0) {
        code = parsed.code.trim();
      }
    } catch {
      // Ignore non-JSON error bodies.
    }
    throw new ApiRequestError(res.status, message, code);
  }

  return (await res.json()) as { sessionId: string };
}
