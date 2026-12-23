import {
  MAX_FEATURE_TITLE_CHARS,
  MAX_TASK_TITLE_CHARS,
  countUnicodeChars,
  normalizePathForCompare,
  type FeatureAdvanceMode,
  type FeatureStatus,
  type FeatureTask,
  type FeatureTaskStatus,
  type FeatureView,
  type WorkflowRunStatus,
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
    return "Các trường thông tin không được chứa ký tự rỗng (NUL).";
  }
  if (!normalizePathForCompare(workspacePath)) {
    return "Vui lòng chọn dự án.";
  }
  if (!requirement.trim()) {
    return "Vui lòng nhập yêu cầu cho Feature.";
  }
  if (countUnicodeChars(title.trim()) > MAX_FEATURE_TITLE_CHARS) {
    return `Tiêu đề Feature tối đa ${MAX_FEATURE_TITLE_CHARS} ký tự.`;
  }
  return null;
}

export function validateTaskDraft(draft: TaskDraftInput): string | null {
  const title = draft.title ?? "";
  const description = draft.description ?? "";
  const model = draft.model ?? "";

  if (title.includes("\0") || description.includes("\0") || model.includes("\0")) {
    return "Các trường task không được chứa ký tự rỗng (NUL).";
  }
  const trimmedTitle = title.trim();
  if (!trimmedTitle) {
    return "Tiêu đề task không được để trống.";
  }
  if (countUnicodeChars(trimmedTitle) > MAX_TASK_TITLE_CHARS) {
    return `Tiêu đề task tối đa ${MAX_TASK_TITLE_CHARS} ký tự.`;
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
      return "Đang phân tích";
    case "plan_failed":
      return "Phân tích lỗi";
    case "draft":
      return "Nháp";
    case "waiting_confirm":
      return "Chờ xác nhận";
    case "running":
      return "Đang chạy";
    case "paused":
      return "Tạm dừng";
    case "done":
      return "Hoàn tất";
    case "ready":
      return "Sẵn sàng";
  }
}

export function featureTaskStatusLabel(status: FeatureTaskStatus): string {
  switch (status) {
    case "draft":
      return "Nháp";
    case "todo":
      return "Chờ làm";
    case "reopen":
      return "Mở lại";
    case "doing":
      return "Đang làm";
    case "review":
      return "Chờ duyệt";
    case "done":
      return "Hoàn tất";
    case "failed":
      return "Lỗi";
  }
}

export function featureAdvanceModeLabel(mode: FeatureAdvanceMode): string {
  switch (mode) {
    case "auto":
      return "Tự động";
    case "confirm":
      return "Chờ xác nhận";
  }
}
