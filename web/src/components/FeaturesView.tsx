import { useEffect, useMemo, useState } from "react";
import {
  addFeatureTask,
  cancelFeature,
  confirmFeature,
  decideFeatureCheckpoint,
  deleteFeature,
  deleteFeatureTask,
  formatApiError,
  pauseFeature,
  planFeature,
  reorderFeatureTasks,
  resumeFeature,
  runFeature,
  runFeatureTask,
  updateFeature,
  updateFeatureTask,
} from "../api";
import {
  SUPPORTED_AGENT_OPTIONS,
  agentDisplayName,
  formatModelOptionLabel,
  isAgentEnabled,
  modelsForAgent,
  type SelectableAgentType,
} from "../lib/agents";
import {
  AUTONOMY_LEVEL_OPTIONS,
  FeatureMergeConflictError,
  MAX_TASK_TITLE_CHARS,
  activeCheckpointReviewTaskId,
  activeFeatureBanners,
  autonomyLevelDescription,
  canCancelFeature,
  canEditTaskStatusRow,
  canPauseFeature,
  canResumeFeature,
  canRunTaskRow,
  computeFeatureBadgeCounts,
  computeReorderedTaskIds,
  exportFeatureTemplate,
  featureStatusLabel,
  featureTaskStatusLabel,
  filterFeatures,
  getFeatureDetail,
  getFeatureDiff,
  mergeFeatureBranch,
  normalizeExecutionPolicy,
  resolveFeatureMergeConflict,
  resolveFeatureWaves,
  supervisorEventKindLabel,
  updateFeaturePolicy,
  validateTaskDraft,
  type AutonomyLevel,
  type ExecutionPolicy,
  type FailurePolicy,
  type FeatureAggregateDiff,
  type FeatureDetailResponse,
  type FeatureStatusFilter,
  type FeatureTaskWithDag,
  type MergeConflictSummary,
  type SupervisorEvent,
  type WorkflowTemplateWithPolicy,
} from "../lib/features";
import {
  countUnicodeChars,
  type AgentModelCatalog,
  type AgentModelInfo,
  type AgentType,
  type CodingAgentSettings,
  type FeatureAdvanceMode,
  type FeatureTask,
  type FeatureTaskStatus,
  type FeatureView,
  type Project,
} from "../types";
import { FeatureCreateSheet } from "./FeatureCreateSheet";

export interface FeaturesViewProps {
  features: FeatureView[];
  selectedFeatureId: string | null;
  projects: Project[];
  availableModels?: AgentModelInfo[];
  defaultModelId?: string | null;
  modelsCatalog?: AgentModelCatalog | null;
  codingAgentSettings?: CodingAgentSettings | null;
  workflowTemplates?: WorkflowTemplateWithPolicy[];
  loading: boolean;
  loadError?: string | null;
  onDismissLoadError?: () => void;
  onBackToInbox: () => void;
  onSelectFeature: (featureId: string | null) => void;
  onOpenSession: (sessionId: string) => void;
  onFeatureUpserted?: (feature: FeatureView) => void;
  onFeatureDeleted?: (id: string) => void;
  onRefresh: () => Promise<void>;
}

type ConfirmModalState =
  | { kind: "delete_feature"; feature: FeatureView }
  | { kind: "cancel_run"; feature: FeatureView; stopActiveSession: boolean }
  | { kind: "delete_task"; feature: FeatureView; task: FeatureTask };

interface TaskEditorState {
  mode: "add" | "edit";
  taskId?: string;
  title: string;
  description: string;
  acceptanceCriteriaText: string;
  agentType: SelectableAgentType | "";
  model: string;
  validationError: string | null;
}

const STATUS_FILTER_OPTIONS: ReadonlyArray<{
  value: FeatureStatusFilter;
  label: string;
}> = [
  { value: "all", label: "All" },
  { value: "active", label: "Running" },
  { value: "draft", label: "Draft" },
  { value: "done", label: "Done" },
];

function isFeatureRunBusy(feature: FeatureView): boolean {
  if (feature.progress.status === "planning") return true;
  const runId = (feature.activeRunId ?? "").trim();
  const runStatus = feature.progress.activeRunStatus;
  return (
    runId.length > 0 &&
    (runStatus === "running" ||
      runStatus === "waiting_checkpoint" ||
      runStatus === "paused")
  );
}

function parseAcceptanceCriteriaLines(raw: string): string[] {
  return raw
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
}

function isSelectableAgent(agent: AgentType): agent is SelectableAgentType {
  return SUPPORTED_AGENT_OPTIONS.some((opt) => opt.value === agent);
}

function formatSupervisorTime(tsMs: number): string {
  if (!Number.isFinite(tsMs) || tsMs <= 0) return "";
  try {
    return new Date(tsMs).toLocaleTimeString([], {
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit",
    });
  } catch {
    return "";
  }
}

function mergeTaskDagFields(
  baseTasks: readonly FeatureTask[],
  detailTasks?: readonly FeatureTaskWithDag[]
): FeatureTaskWithDag[] {
  if (!detailTasks || detailTasks.length === 0) {
    return baseTasks.map((task) => ({ ...task }));
  }
  const byId = new Map<string, FeatureTaskWithDag>();
  for (const dt of detailTasks) {
    byId.set(dt.id, dt);
  }
  return baseTasks.map((task) => {
    const extra = byId.get(task.id);
    if (!extra) return { ...task };
    return {
      ...task,
      dependsOn: extra.dependsOn,
      fallbackAgents: extra.fallbackAgents,
      worktreeBranch: extra.worktreeBranch,
    };
  });
}

function sortSupervisorEventsDesc(
  events: readonly SupervisorEvent[]
): SupervisorEvent[] {
  return events
    .map((event, index) => ({ event, index }))
    .sort(
      (a, b) =>
        b.event.createdAt - a.event.createdAt || b.index - a.index
    )
    .map((item) => item.event);
}

export function FeaturesView({
  features,
  selectedFeatureId,
  projects,
  availableModels = [],
  defaultModelId = null,
  modelsCatalog = null,
  codingAgentSettings = null,
  workflowTemplates,
  loading,
  loadError = null,
  onDismissLoadError,
  onBackToInbox,
  onSelectFeature,
  onOpenSession,
  onFeatureUpserted,
  onFeatureDeleted,
  onRefresh,
}: FeaturesViewProps) {
  const [createSheetOpen, setCreateSheetOpen] = useState(false);
  const [projectFilter, setProjectFilter] = useState("");
  const [statusFilter, setStatusFilter] = useState<FeatureStatusFilter>("all");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [detail, setDetail] = useState<FeatureDetailResponse | null>(null);
  const [taskViewMode, setTaskViewMode] = useState<"wave" | "list">("wave");
  const [supervisorExpanded, setSupervisorExpanded] = useState(false);
  const [showExportTemplateInput, setShowExportTemplateInput] = useState(false);
  const [templateName, setTemplateName] = useState("");
  const [templateSavedMessage, setTemplateSavedMessage] = useState<
    string | null
  >(null);
  const [mergeMessage, setMergeMessage] = useState<string | null>(null);
  const [mergeError, setMergeError] = useState<string | null>(null);
  const [mergeConflict, setMergeConflict] =
    useState<MergeConflictSummary | null>(null);
  const [aggDiffOpen, setAggDiffOpen] = useState(false);
  const [aggDiffLoading, setAggDiffLoading] = useState(false);
  const [aggDiffError, setAggDiffError] = useState<string | null>(null);
  const [aggDiff, setAggDiff] = useState<FeatureAggregateDiff | null>(null);
  const [reqExpanded, setReqExpanded] = useState(false);
  const [planNote, setPlanNote] = useState("");
  const [showPlanNoteInput, setShowPlanNoteInput] = useState(false);
  const [checkpointNote, setCheckpointNote] = useState("");
  const [taskEditor, setTaskEditor] = useState<TaskEditorState | null>(null);
  const [expandedTaskIds, setExpandedTaskIds] = useState<
    Record<string, boolean>
  >({});
  const [confirmModal, setConfirmModal] = useState<ConfirmModalState | null>(
    null
  );

  const badgeCounts = useMemo(
    () => computeFeatureBadgeCounts(features),
    [features]
  );

  const banners = useMemo(() => activeFeatureBanners(features), [features]);

  const filteredFeatures = useMemo(
    () =>
      filterFeatures(features, {
        projectWorkspacePath: projectFilter || null,
        statusFilter,
      }),
    [features, projectFilter, statusFilter]
  );

  const selectedFeature = useMemo(() => {
    if (!selectedFeatureId) return null;
    return features.find((item) => item.id === selectedFeatureId) ?? null;
  }, [features, selectedFeatureId]);

  const enabledAgents = useMemo(
    () =>
      SUPPORTED_AGENT_OPTIONS.filter((opt) =>
        isAgentEnabled(codingAgentSettings, opt.value)
      ),
    [codingAgentSettings]
  );

  const checkpointTaskId = useMemo(
    () => activeCheckpointReviewTaskId(selectedFeature),
    [selectedFeature]
  );

  // Reset detail-scoped transient state when switching features.
  useEffect(() => {
    setError(null);
    setDetail(null);
    setTaskViewMode("wave");
    setSupervisorExpanded(false);
    setShowExportTemplateInput(false);
    setTemplateName("");
    setTemplateSavedMessage(null);
    setMergeMessage(null);
    setMergeError(null);
    setMergeConflict(null);
    setAggDiffOpen(false);
    setAggDiffLoading(false);
    setAggDiffError(null);
    setAggDiff(null);
    setReqExpanded(false);
    setPlanNote("");
    setShowPlanNoteInput(false);
    setCheckpointNote("");
    setTaskEditor(null);
    setExpandedTaskIds({});
    setConfirmModal(null);
  }, [selectedFeatureId]);

  const selectedFeatureUpdatedAt = selectedFeature?.updatedAt ?? null;
  const selectedFeatureRunStatus =
    selectedFeature?.progress.activeRunStatus ?? null;

  // Fetch enriched feature detail (waves, policy, dirtyWarning, supervisorEvents, evaluationReport).
  useEffect(() => {
    if (!selectedFeatureId) return;
    let cancelled = false;
    void getFeatureDetail(selectedFeatureId)
      .then((loaded) => {
        if (!cancelled) {
          setDetail(loaded);
        }
      })
      .catch(() => {
        // Keep base FeatureView data when detail enrichment cannot load.
      });
    return () => {
      cancelled = true;
    };
  }, [selectedFeatureId, selectedFeatureUpdatedAt, selectedFeatureRunStatus]);

  // Clear stale checkpoint note whenever active checkpoint task changes.
  useEffect(() => {
    setCheckpointNote("");
  }, [checkpointTaskId]);

  // Clear stale detail modals if the selected feature is missing (e.g., deleted remotely).
  useEffect(() => {
    if (selectedFeatureId !== null && !selectedFeature && !loading) {
      setConfirmModal(null);
      setTaskEditor(null);
    }
  }, [selectedFeatureId, selectedFeature, loading]);

  // Escape dismissal for task editor and confirmation modal.
  useEffect(() => {
    if (!taskEditor && !confirmModal) return;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || busy) return;
      if (confirmModal) {
        setConfirmModal(null);
      } else if (taskEditor) {
        setTaskEditor(null);
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [taskEditor, confirmModal, busy]);

  const runMutation = async (
    action: () => Promise<FeatureView>,
    fallbackMessage: string,
    onSuccess?: (updated: FeatureView) => void
  ) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      const updated = await action();
      onFeatureUpserted?.(updated);
      onSuccess?.(updated);
      void onRefresh();
    } catch (err) {
      setError(formatApiError(err, fallbackMessage));
    } finally {
      setBusy(false);
    }
  };

  const handlePolicyMutation = async (
    featureId: string,
    nextPolicy: ExecutionPolicy
  ) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      const updated = await updateFeaturePolicy(featureId, nextPolicy);
      setDetail(updated);
      onFeatureUpserted?.(updated);
      void onRefresh();
    } catch (err) {
      setError(
        formatApiError(err, "Failed to update Orchestrator Policy.")
      );
    } finally {
      setBusy(false);
    }
  };

  const handleToggleAggregateDiff = async (feature: FeatureView) => {
    if (aggDiffOpen) {
      setAggDiffOpen(false);
      return;
    }
    setAggDiffOpen(true);
    setAggDiffLoading(true);
    setAggDiffError(null);
    try {
      const data = await getFeatureDiff(feature.id);
      setAggDiff(data);
    } catch (err) {
      setAggDiff(null);
      setAggDiffError(
        formatApiError(err, "Failed to load aggregate feature diff.")
      );
    } finally {
      setAggDiffLoading(false);
    }
  };

  const handleMergeFeature = async (feature: FeatureView) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    setMergeMessage(null);
    setMergeError(null);
    setMergeConflict(null);
    setAggDiffOpen(false);
    setAggDiffLoading(false);
    setAggDiffError(null);
    setAggDiff(null);
    try {
      const result = await mergeFeatureBranch(feature.id);
      setDetail(result.feature);
      onFeatureUpserted?.(result.feature);
      setMergeMessage("Merged feature branch into base branch.");
      void onRefresh();
    } catch (err) {
      if (err instanceof FeatureMergeConflictError && err.conflict) {
        setMergeConflict(err.conflict);
        setMergeError(err.message);
      } else {
        setMergeError(formatApiError(err, "Failed to merge feature branch."));
      }
    } finally {
      setBusy(false);
    }
  };

  const handleResolveMergeConflict = async (feature: FeatureView) => {
    if (busy || !mergeConflict) return;
    setBusy(true);
    setMergeError(null);
    try {
      const result = await resolveFeatureMergeConflict(
        feature.id,
        mergeConflict
      );
      setMergeConflict(null);
      setMergeMessage("Started conflict resolution session.");
      void onRefresh();
      onOpenSession(result.sessionId);
    } catch (err) {
      setMergeError(
        formatApiError(err, "Failed to start conflict resolution session.")
      );
    } finally {
      setBusy(false);
    }
  };

  const handleExportTemplate = async (feature: FeatureView) => {
    if (busy) return;
    const trimmed = templateName.trim();
    if (!trimmed) {
      setError("Template name cannot be empty.");
      return;
    }
    setBusy(true);
    setError(null);
    setTemplateSavedMessage(null);
    try {
      const saved = await exportFeatureTemplate(feature.id, trimmed);
      setShowExportTemplateInput(false);
      setTemplateName("");
      setTemplateSavedMessage(`Saved template "${saved.name}".`);
      void onRefresh();
    } catch (err) {
      setError(formatApiError(err, "Failed to save template."));
    } finally {
      setBusy(false);
    }
  };

  const toggleTaskExpanded = (taskId: string) => {
    setExpandedTaskIds((prev) => ({
      ...prev,
      [taskId]: !prev[taskId],
    }));
  };

  const openAddTaskEditor = () => {
    setTaskEditor({
      mode: "add",
      title: "",
      description: "",
      acceptanceCriteriaText: "",
      agentType: "",
      model: "",
      validationError: null,
    });
  };

  const openEditTaskEditor = (task: FeatureTask) => {
    setTaskEditor({
      mode: "edit",
      taskId: task.id,
      title: task.title,
      description: task.description ?? "",
      acceptanceCriteriaText: (task.acceptanceCriteria ?? []).join("\n"),
      agentType:
        task.agentType && isSelectableAgent(task.agentType)
          ? task.agentType
          : "",
      model: task.model ?? "",
      validationError: null,
    });
  };

  const handleSaveTaskEditor = async () => {
    if (!taskEditor || !selectedFeature || busy) return;
    const validationError = validateTaskDraft({
      title: taskEditor.title,
      description: taskEditor.description,
      model: taskEditor.model,
    });
    if (validationError) {
      setTaskEditor((prev) => (prev ? { ...prev, validationError } : prev));
      return;
    }

    const criteria = parseAcceptanceCriteriaLines(
      taskEditor.acceptanceCriteriaText
    );
    const trimmedTitle = taskEditor.title.trim();
    const trimmedDescription = taskEditor.description.trim();
    const trimmedModel = taskEditor.model.trim();

    const editTaskId = taskEditor.taskId;
    if (taskEditor.mode === "edit" && !editTaskId) return;

    setBusy(true);
    setError(null);
    setTaskEditor((prev) => (prev ? { ...prev, validationError: null } : prev));
    try {
      let updated: FeatureView;
      if (taskEditor.mode === "add") {
        updated = await addFeatureTask(selectedFeature.id, {
          title: trimmedTitle,
          description: trimmedDescription || undefined,
          acceptanceCriteria: criteria.length > 0 ? criteria : undefined,
          agentType: taskEditor.agentType || undefined,
          model: trimmedModel || undefined,
        });
      } else {
        updated = await updateFeatureTask(selectedFeature.id, editTaskId!, {
          title: trimmedTitle,
          description: trimmedDescription,
          acceptanceCriteria: criteria,
          agentType: taskEditor.agentType || null,
          model: trimmedModel,
        });
      }
      onFeatureUpserted?.(updated);
      setTaskEditor(null);
      void onRefresh();
    } catch (err) {
      const msg = formatApiError(
        err,
        taskEditor.mode === "add"
          ? "Failed to add task."
          : "Failed to update task."
      );
      setTaskEditor((prev) =>
        prev ? { ...prev, validationError: msg } : prev
      );
    } finally {
      setBusy(false);
    }
  };

  const handleConfirmModalSubmit = async () => {
    if (!confirmModal || busy) return;
    setBusy(true);
    setError(null);
    try {
      if (confirmModal.kind === "delete_feature") {
        const deletedId = confirmModal.feature.id;
        await deleteFeature(deletedId);
        onFeatureDeleted?.(deletedId);
        if (selectedFeatureId === deletedId) {
          onSelectFeature(null);
        }
      } else if (confirmModal.kind === "cancel_run") {
        const updated = await cancelFeature(confirmModal.feature.id, {
          stopActiveSession: confirmModal.stopActiveSession,
        });
        onFeatureUpserted?.(updated);
      } else if (confirmModal.kind === "delete_task") {
        const updated = await deleteFeatureTask(
          confirmModal.feature.id,
          confirmModal.task.id
        );
        onFeatureUpserted?.(updated);
      }
      setConfirmModal(null);
      void onRefresh();
    } catch (err) {
      setError(formatApiError(err, "Action failed."));
      setConfirmModal(null);
    } finally {
      setBusy(false);
    }
  };

  const renderAgentOptions = (currentAgent?: AgentType | null) => {
    const hasCurrent =
      currentAgent &&
      enabledAgents.some((opt) => opt.value === currentAgent);
    return (
      <>
        {currentAgent && !hasCurrent && (
          <option value={currentAgent}>
            {agentDisplayName(currentAgent)} (disabled)
          </option>
        )}
        {enabledAgents.map((opt) => (
          <option key={opt.value} value={opt.value}>
            {opt.label}
          </option>
        ))}
      </>
    );
  };

  const renderTaskEditorSheet = () => {
    if (!taskEditor || !selectedFeature) return null;
    const effectiveAgent: AgentType =
      taskEditor.agentType || selectedFeature.defaultAgent;
    const modelOptions = modelsForAgent(
      modelsCatalog,
      effectiveAgent,
      availableModels
    );
    const titleChars = countUnicodeChars(taskEditor.title.trim());
    const titleTooLong = titleChars > MAX_TASK_TITLE_CHARS;

    return (
      <div
        className="sheet-backdrop"
        onClick={(e) => {
          if (e.target === e.currentTarget && !busy) {
            setTaskEditor(null);
          }
        }}
      >
        <div
          className="sheet sheet--tall"
          role="dialog"
          aria-modal="true"
          aria-label={
            taskEditor.mode === "add" ? "Add Task" : "Edit Task"
          }
        >
          <div className="sheet-handle" />
          <div className="sheet-header">
            <h3 className="sheet-title">
              {taskEditor.mode === "add" ? "Add Task" : "Edit Task"}
            </h3>
            <button
              type="button"
              className="icon-btn"
              aria-label="Close"
              disabled={busy}
              onClick={() => setTaskEditor(null)}
            >
              ×
            </button>
          </div>

          <form
            className="sheet-body"
            onSubmit={(e) => {
              e.preventDefault();
              void handleSaveTaskEditor();
            }}
          >
            {taskEditor.validationError && (
              <div
                className="banner banner--error"
                style={{ margin: 0 }}
                role="alert"
              >
                <span>{taskEditor.validationError}</span>
              </div>
            )}

            <div className="field-group">
              <div className="feat-field-head">
                <label className="field-label" htmlFor="feat-task-title">
                  Task title *
                </label>
                <span
                  className={`feat-char-counter ${
                    titleTooLong ? "feat-char-counter--error" : ""
                  }`}
                >
                  {titleChars}/{MAX_TASK_TITLE_CHARS}
                </span>
              </div>
              <input
                id="feat-task-title"
                type="text"
                className="text-input"
                placeholder="e.g. Design SQLite schema for notifications..."
                value={taskEditor.title}
                disabled={busy}
                onChange={(e) =>
                  setTaskEditor((prev) =>
                    prev
                      ? { ...prev, title: e.target.value, validationError: null }
                      : prev
                  )
                }
              />
            </div>

            <div className="field-group">
              <label className="field-label" htmlFor="feat-task-desc">
                Description
              </label>
              <textarea
                id="feat-task-desc"
                className="text-area"
                rows={3}
                placeholder="Implementation notes, relevant files, or constraints..."
                value={taskEditor.description}
                disabled={busy}
                onChange={(e) =>
                  setTaskEditor((prev) =>
                    prev
                      ? {
                          ...prev,
                          description: e.target.value,
                          validationError: null,
                        }
                      : prev
                  )
                }
              />
            </div>

            <div className="field-group">
              <label className="field-label" htmlFor="feat-task-criteria">
                Acceptance criteria (one per line)
              </label>
              <textarea
                id="feat-task-criteria"
                className="text-area"
                rows={3}
                placeholder={"API returns 200 with valid JSON\nUnit tests pass"}
                value={taskEditor.acceptanceCriteriaText}
                disabled={busy}
                onChange={(e) =>
                  setTaskEditor((prev) =>
                    prev
                      ? { ...prev, acceptanceCriteriaText: e.target.value }
                      : prev
                  )
                }
              />
            </div>

            <div className="feat-form-grid">
              <div className="field-group">
                <label className="field-label" htmlFor="feat-task-agent">
                  Override Agent (optional)
                </label>
                <select
                  id="feat-task-agent"
                  className="select-input"
                  value={taskEditor.agentType}
                  disabled={busy}
                  onChange={(e) =>
                    setTaskEditor((prev) =>
                      prev
                        ? {
                            ...prev,
                            agentType: e.target.value as
                              | SelectableAgentType
                              | "",
                            model: "",
                          }
                        : prev
                    )
                  }
                >
                  <option value="">
                    Use Feature default ({agentDisplayName(selectedFeature.defaultAgent)})
                  </option>
                  {renderAgentOptions(taskEditor.agentType || null)}
                </select>
              </div>

              <div className="field-group">
                <label className="field-label" htmlFor="feat-task-model">
                  Override Model (optional)
                </label>
                <select
                  id="feat-task-model"
                  className="select-input"
                  value={taskEditor.model}
                  disabled={busy}
                  onChange={(e) =>
                    setTaskEditor((prev) =>
                      prev ? { ...prev, model: e.target.value } : prev
                    )
                  }
                >
                  <option value="">
                    {selectedFeature.defaultModel
                      ? `Use Feature default (${selectedFeature.defaultModel})`
                      : "System default"}
                  </option>
                  {taskEditor.model &&
                    !modelOptions.some((m) => m.id === taskEditor.model) && (
                      <option value={taskEditor.model}>{taskEditor.model}</option>
                    )}
                  {modelOptions.map((m) => (
                    <option key={m.id} value={m.id}>
                      {formatModelOptionLabel(m)}
                    </option>
                  ))}
                </select>
              </div>
            </div>

            <div className="action-btn-row">
              <button
                type="button"
                className="btn"
                disabled={busy}
                onClick={() => setTaskEditor(null)}
              >
                Cancel
              </button>
              <button
                type="submit"
                className="btn btn--primary"
                disabled={busy || titleTooLong}
              >
                {busy
                  ? "Saving..."
                  : taskEditor.mode === "add"
                    ? "Add Task"
                    : "Save Changes"}
              </button>
            </div>
          </form>
        </div>
      </div>
    );
  };

  const renderDetailView = (feature: FeatureView) => {
    const isRunBusy = isFeatureRunBusy(feature);
    const isPlanning = feature.progress.status === "planning";
    const canConfirm =
      !feature.confirmed && feature.tasks.length > 0 && !isPlanning;
    const canReplan = !feature.confirmed || feature.progress.status === "plan_failed";
    const hasReviewTask = feature.tasks.some(
      (task) => task.status === "review"
    );
    const hasRunnableTasks =
      !hasReviewTask &&
      feature.tasks.some(
        (task) =>
          task.status === "todo" ||
          task.status === "reopen" ||
          task.status === "failed"
      );
    const showPause = canPauseFeature(feature);
    const showResume = canResumeFeature(feature);
    const showCancel = canCancelFeature(feature);
    const showDelete = !isRunBusy;
    const activeDetail = detail && detail.id === feature.id ? detail : null;
    const orderedTasks = mergeTaskDagFields(
      [...feature.tasks].sort((a, b) => a.order - b.order),
      activeDetail?.tasks
    );
    const taskIndexById = new Map<string, { idx: number; title: string }>();
    orderedTasks.forEach((task, idx) => {
      taskIndexById.set(task.id, { idx, title: task.title });
    });
    const waves = resolveFeatureWaves(
      orderedTasks,
      activeDetail && activeDetail.tasks.length === orderedTasks.length
        ? activeDetail.waves
        : undefined
    );
    const policy = normalizeExecutionPolicy(activeDetail?.executionPolicy);
    const supervisorEvents = sortSupervisorEventsDesc(
      activeDetail?.supervisorEvents ?? []
    );
    const latestSupervisorEvent = supervisorEvents[0] ?? null;
    const dirtyWarning = activeDetail?.dirtyWarning?.trim() ?? "";
    const evaluationReport = activeDetail?.evaluationReport?.trim() ?? "";
    const featureBranch = activeDetail?.featureBranch?.trim() ?? "";
    const baseBranch = activeDetail?.baseBranch?.trim() ?? "";
    const featureModels = modelsForAgent(
      modelsCatalog,
      feature.defaultAgent,
      availableModels
    );

    const handleAdvanceModeChange = (mode: FeatureAdvanceMode) => {
      if (busy || feature.advanceMode === mode) return;
      void runMutation(
        () => updateFeature(feature.id, { advanceMode: mode }),
        "Failed to update advance mode."
      );
    };

    const handleUpdateTaskStatus = (
      taskId: string,
      status: FeatureTaskStatus
    ) => {
      void runMutation(
        () => updateFeatureTask(feature.id, taskId, { status }),
        "Failed to update task status."
      );
    };

    const handleReorder = (taskId: string, direction: "up" | "down") => {
      const nextIds = computeReorderedTaskIds(orderedTasks, taskId, direction);
      if (!nextIds) return;
      void runMutation(
        () => reorderFeatureTasks(feature.id, nextIds),
        "Failed to reorder tasks."
      );
    };

    const renderTaskCard = (task: FeatureTaskWithDag, idx: number) => {
      const isCheckpointTask =
        checkpointTaskId !== null && task.id === checkpointTaskId;
      const isNonCheckpointReview =
        feature.confirmed &&
        task.status === "review" &&
        !isCheckpointTask;
      const isExpanded = Boolean(expandedTaskIds[task.id]);
      const hasDetails = Boolean(
        task.description?.trim() ||
          (task.acceptanceCriteria?.length ?? 0) > 0 ||
          task.outputSummary?.trim()
      );
      const taskAgent = task.agentType ?? null;
      const effectiveTaskAgent = taskAgent ?? feature.defaultAgent;
      const dependsOn = (task.dependsOn ?? []).filter(
        (dep) => dep.trim().length > 0
      );
      const fallbackAgents = task.fallbackAgents ?? [];
      const canMutateStatus = canEditTaskStatusRow(busy, isCheckpointTask);
      const isDoing = task.status === "doing";

      return (
        <article
          key={task.id}
          className={`feat-card feat-task-card ${
            isCheckpointTask ? "feat-task-card--checkpoint" : ""
          }`}
        >
          <div className="feat-task-head">
            <div className="feat-task-title-wrap">
              <span className="feat-task-order">#{idx + 1}</span>
              <h4 className="feat-task-title">{task.title}</h4>
            </div>
            <span className={`feat-pill feat-pill--task-${task.status}`}>
              {featureTaskStatusLabel(task.status)}
            </span>
          </div>

          <div className="feat-meta-row">
            <span
              className="feat-meta-badge"
              title={
                taskAgent
                  ? `Override agent: ${agentDisplayName(taskAgent)}`
                  : `Default agent: ${agentDisplayName(effectiveTaskAgent)}`
              }
            >
              {agentDisplayName(effectiveTaskAgent)}
            </span>
            {task.model?.trim() && (
              <span className="feat-meta-badge mono">{task.model}</span>
            )}
            {dependsOn.map((depId) => {
              const target = taskIndexById.get(depId);
              const chipLabel = target
                ? `← #${target.idx + 1}`
                : `← ${depId.slice(0, 8)}`;
              return (
                <span
                  key={`${task.id}-dep-${depId}`}
                  className="feat-meta-badge mono"
                  title={
                    target
                      ? `Depends on #${target.idx + 1}: ${target.title}`
                      : `Depends on: ${depId}`
                  }
                  style={{
                    color: "var(--accent-cyan-ink)",
                    borderColor: "var(--accent-cyan-border)",
                    background: "var(--accent-cyan-surface)",
                  }}
                >
                  {chipLabel}
                </span>
              );
            })}
            {fallbackAgents.length > 0 && (
              <span className="feat-meta-badge">
                Fallback: {fallbackAgents.map(agentDisplayName).join(", ")}
              </span>
            )}
            {hasDetails && (
              <button
                type="button"
                className="inline-link-btn feat-link-touch"
                aria-expanded={isExpanded}
                onClick={() => toggleTaskExpanded(task.id)}
              >
                {isExpanded ? "Hide details ▾" : "Details ▸"}
              </button>
            )}
          </div>

          {isExpanded && hasDetails && (
            <div className="feat-task-details">
              {task.description?.trim() && (
                <p className="feat-task-desc">{task.description}</p>
              )}
              {(task.acceptanceCriteria?.length ?? 0) > 0 && (
                <div className="feat-task-criteria">
                  <span className="field-label">Acceptance criteria</span>
                  <ul>
                    {task.acceptanceCriteria!.map((criterion, ci) => (
                      <li key={`${task.id}-ac-${ci}`}>{criterion}</li>
                    ))}
                  </ul>
                </div>
              )}
              {task.outputSummary?.trim() && (
                <div className="feat-task-output">
                  <span className="field-label">Output summary</span>
                  <pre className="feat-code-box">{task.outputSummary}</pre>
                </div>
              )}
            </div>
          )}

          {task.lastError?.trim() && (
            <div
              className="banner banner--error"
              style={{ margin: 0 }}
              role="alert"
            >
              <span>{task.lastError}</span>
            </div>
          )}

          {!feature.confirmed ? (
            <div className="feat-controls-row">
              <button
                type="button"
                className="btn btn--sm feat-touch-btn"
                aria-label={`Move task ${idx + 1} up`}
                disabled={busy || idx === 0}
                onClick={() => handleReorder(task.id, "up")}
              >
                ↑
              </button>
              <button
                type="button"
                className="btn btn--sm feat-touch-btn"
                aria-label={`Move task ${idx + 1} down`}
                disabled={busy || idx === orderedTasks.length - 1}
                onClick={() => handleReorder(task.id, "down")}
              >
                ↓
              </button>
              <button
                type="button"
                className="btn btn--sm feat-touch-btn"
                disabled={busy}
                onClick={() => openEditTaskEditor(task)}
              >
                Edit
              </button>
              <button
                type="button"
                className="btn btn--danger btn--sm feat-touch-btn"
                disabled={busy}
                onClick={() =>
                  setConfirmModal({
                    kind: "delete_task",
                    feature,
                    task,
                  })
                }
              >
                Delete
              </button>
            </div>
          ) : (
            <>
              {isCheckpointTask && (
                <div
                  className="feat-checkpoint-card"
                  aria-label="Confirm task result"
                >
                  <div className="feat-checkpoint-head">
                    <span className="feat-pill feat-pill--waiting_confirm">
                      Awaiting checkpoint approval
                    </span>
                  </div>

                  <div className="field-group">
                    <label
                      className="field-label"
                      htmlFor={`feat-cp-note-${task.id}`}
                    >
                      Approval note / retry instructions (optional)
                    </label>
                    <textarea
                      id={`feat-cp-note-${task.id}`}
                      className="text-area"
                      rows={2}
                      placeholder="Enter feedback or adjustments for the agent..."
                      value={checkpointNote}
                      disabled={busy}
                      onChange={(e) => setCheckpointNote(e.target.value)}
                    />
                  </div>

                  <div className="feat-controls-row">
                    <button
                      type="button"
                      className="btn btn--primary btn--sm feat-touch-btn"
                      disabled={busy}
                      onClick={() =>
                        void runMutation(
                          () =>
                            decideFeatureCheckpoint(feature.id, {
                              action: "continue",
                              note: checkpointNote.trim() || undefined,
                            }),
                          "Failed to confirm and continue.",
                          () => setCheckpointNote("")
                        )
                      }
                    >
                      Confirm &amp; Continue
                    </button>
                    <button
                      type="button"
                      className="btn btn--sm feat-touch-btn"
                      disabled={busy}
                      onClick={() =>
                        void runMutation(
                          () =>
                            decideFeatureCheckpoint(feature.id, {
                              action: "retry",
                              retrySessionMode: "reuse",
                              note: checkpointNote.trim() || undefined,
                            }),
                          "Failed to retry task in same session.",
                          () => setCheckpointNote("")
                        )
                      }
                    >
                      Retry (same session)
                    </button>
                    <button
                      type="button"
                      className="btn btn--sm feat-touch-btn"
                      disabled={busy}
                      onClick={() =>
                        void runMutation(
                          () =>
                            decideFeatureCheckpoint(feature.id, {
                              action: "retry",
                              retrySessionMode: "new",
                              note: checkpointNote.trim() || undefined,
                            }),
                          "Failed to retry task in new session.",
                          () => setCheckpointNote("")
                        )
                      }
                    >
                      Retry (new session)
                    </button>
                    <button
                      type="button"
                      className="btn btn--danger btn--sm feat-touch-btn"
                      disabled={busy}
                      onClick={() =>
                        setConfirmModal({
                          kind: "cancel_run",
                          feature,
                          stopActiveSession: false,
                        })
                      }
                    >
                      Cancel run
                    </button>
                  </div>
                </div>
              )}

              {isNonCheckpointReview && (
                <div className="feat-controls-row">
                  <button
                    type="button"
                    className="btn btn--primary btn--sm feat-touch-btn"
                    disabled={busy || isRunBusy}
                    onClick={() => handleUpdateTaskStatus(task.id, "done")}
                  >
                    Mark done
                  </button>
                  <button
                    type="button"
                    className="btn btn--sm feat-touch-btn"
                    disabled={busy || isRunBusy}
                    onClick={() =>
                      void runMutation(
                        () => runFeatureTask(feature.id, task.id),
                        "Failed to rerun task."
                      )
                    }
                  >
                    Rerun task
                  </button>
                  {task.latestSessionId?.trim() && (
                    <button
                      type="button"
                      className="btn btn--sm feat-touch-btn"
                      onClick={() => onOpenSession(task.latestSessionId!)}
                    >
                      Open Chat
                    </button>
                  )}
                </div>
              )}

              {!isNonCheckpointReview && (
                <div className="feat-controls-row">
                  {task.status !== "review" &&
                    task.status !== "done" &&
                    task.status !== "draft" && (
                      <button
                        type="button"
                        className="btn btn--primary btn--sm feat-touch-btn"
                        disabled={!canRunTaskRow(busy, isRunBusy, task.status)}
                        onClick={() =>
                          void runMutation(
                            () => runFeatureTask(feature.id, task.id),
                            "Failed to run task."
                          )
                        }
                      >
                        Run
                      </button>
                    )}

                  {task.latestSessionId?.trim() && (
                    <button
                      type="button"
                      className="btn btn--sm feat-touch-btn"
                      onClick={() => onOpenSession(task.latestSessionId!)}
                    >
                      Open Chat
                    </button>
                  )}

                  {!isDoing && !isCheckpointTask && (
                    <>
                      {task.status !== "done" && (
                        <button
                          type="button"
                          className="btn btn--sm feat-touch-btn"
                          disabled={!canMutateStatus}
                          onClick={() =>
                            handleUpdateTaskStatus(task.id, "done")
                          }
                        >
                          Done
                        </button>
                      )}
                      {task.status === "done" && (
                        <button
                          type="button"
                          className="btn btn--sm feat-touch-btn"
                          disabled={!canMutateStatus}
                          onClick={() =>
                            handleUpdateTaskStatus(task.id, "reopen")
                          }
                        >
                          Reopen
                        </button>
                      )}
                      {(task.status === "reopen" ||
                        task.status === "failed") && (
                        <button
                          type="button"
                          className="btn btn--sm feat-touch-btn"
                          disabled={!canMutateStatus}
                          onClick={() =>
                            handleUpdateTaskStatus(task.id, "todo")
                          }
                        >
                          Todo
                        </button>
                      )}
                    </>
                  )}

                  {!isDoing && (
                    <>
                      <button
                        type="button"
                        className="btn btn--sm feat-touch-btn"
                        disabled={busy || isCheckpointTask}
                        onClick={() => openEditTaskEditor(task)}
                      >
                        Edit
                      </button>
                      <button
                        type="button"
                        className="btn btn--danger btn--sm feat-touch-btn"
                        disabled={busy || isCheckpointTask}
                        onClick={() =>
                          setConfirmModal({
                            kind: "delete_task",
                            feature,
                            task,
                          })
                        }
                      >
                        Delete
                      </button>
                    </>
                  )}
                </div>
              )}
            </>
          )}
        </article>
      );
    };

    return (
      <div className="feat-detail-stack">
        {dirtyWarning && (
          <div
            className="feat-card"
            role="alert"
            style={{
              background: "var(--accent-amber-surface)",
              borderColor: "var(--accent-amber-border)",
              color: "var(--accent-amber-ink)",
              gap: 4,
              padding: "11px 14px",
            }}
          >
            <strong style={{ fontSize: 13 }}>Dirty workspace warning</strong>
            <span style={{ fontSize: 12.5, lineHeight: 1.4 }}>
              {dirtyWarning}
            </span>
          </div>
        )}

        {latestSupervisorEvent && (
          <section
            className="feat-card"
            aria-label="Supervisor Events"
            style={{
              background: "var(--accent-primary-surface)",
              borderColor: "var(--accent-primary-border)",
              gap: 8,
            }}
          >
            <div className="feat-card-head" style={{ alignItems: "center" }}>
              <div className="feat-meta-row">
                <span className="feat-pill feat-pill--running">Supervisor</span>
                <span className="feat-count-badge">
                  {supervisorEvents.length} {supervisorEvents.length === 1 ? "event" : "events"}
                </span>
                <span className="feat-meta-badge">
                  {supervisorEventKindLabel(latestSupervisorEvent.kind)}
                </span>
              </div>
              <button
                type="button"
                className="inline-link-btn feat-link-touch"
                aria-expanded={supervisorExpanded}
                onClick={() => setSupervisorExpanded((prev) => !prev)}
              >
                {supervisorExpanded ? "Collapse ▾" : "View all ▸"}
              </button>
            </div>

            <div className="feat-meta-row" style={{ gap: 6 }}>
              {latestSupervisorEvent.stepId && (
                <span className="feat-meta-badge mono">
                  {taskIndexById.has(latestSupervisorEvent.stepId)
                    ? `#${taskIndexById.get(latestSupervisorEvent.stepId)!.idx + 1}`
                    : latestSupervisorEvent.stepId.slice(0, 8)}
                </span>
              )}
              <span
                style={{
                  fontSize: 12.5,
                  color: "var(--text-primary)",
                  lineHeight: 1.4,
                  flex: "1 1 auto",
                  minWidth: 0,
                  wordBreak: "break-word",
                }}
              >
                {latestSupervisorEvent.message ||
                  supervisorEventKindLabel(latestSupervisorEvent.kind)}
              </span>
              {latestSupervisorEvent.createdAt > 0 && (
                <span className="feat-meta-text mono">
                  {formatSupervisorTime(latestSupervisorEvent.createdAt)}
                </span>
              )}
            </div>

            {supervisorExpanded && (
              <div
                style={{
                  display: "flex",
                  flexDirection: "column",
                  gap: 6,
                  paddingTop: 6,
                  borderTop: "1px solid var(--border-hairline)",
                }}
              >
                {supervisorEvents.map((ev, evIdx) => {
                  const target = ev.stepId
                    ? taskIndexById.get(ev.stepId)
                    : undefined;
                  return (
                    <div
                      key={ev.id || `sup-${evIdx}`}
                      style={{
                        display: "flex",
                        flexDirection: "column",
                        gap: 2,
                        padding: "6px 8px",
                        borderRadius: 8,
                        background: "var(--bg-card)",
                        border: "1px solid var(--border-hairline)",
                      }}
                    >
                      <div className="feat-meta-row">
                        <span className="feat-meta-badge">
                          {supervisorEventKindLabel(ev.kind)}
                        </span>
                        {ev.stepId && (
                          <span className="feat-meta-badge mono">
                            {target
                              ? `#${target.idx + 1} ${target.title}`
                              : ev.stepId}
                          </span>
                        )}
                        {ev.createdAt > 0 && (
                          <span className="feat-meta-text mono">
                            {formatSupervisorTime(ev.createdAt)}
                          </span>
                        )}
                      </div>
                      {ev.message && (
                        <span
                          style={{
                            fontSize: 12,
                            color: "var(--text-secondary)",
                            lineHeight: 1.4,
                            wordBreak: "break-word",
                          }}
                        >
                          {ev.message}
                        </span>
                      )}
                    </div>
                  );
                })}
              </div>
            )}
          </section>
        )}

        <section className="feat-card feat-detail-header-card">
          <div className="feat-card-head">
            <h2 className="feat-detail-title">{feature.title}</h2>
            <span className={`feat-pill feat-pill--${feature.progress.status}`}>
              {featureStatusLabel(feature.progress.status)}
            </span>
          </div>

          <div className="feat-meta-row">
            {feature.projectName && (
              <span className="project-tag">{feature.projectName}</span>
            )}
            <span className="feat-meta-text">
              {feature.progress.doneTasks}/{feature.progress.totalTasks} task ·{" "}
              {feature.progress.percent}%
            </span>
            {feature.autoApprove && (
              <span className="feat-pill feat-pill--done">Auto-Approve: On</span>
            )}
            {featureBranch && (
              <span className="feat-meta-badge mono">
                {featureBranch}
                {baseBranch ? ` → ${baseBranch}` : ""}
              </span>
            )}
          </div>

          <div
            className="feat-progress-track"
            role="progressbar"
            aria-valuenow={feature.progress.percent}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-label="Feature progress"
          >
            <div
              className="feat-progress-fill"
              style={{
                width: `${Math.max(0, Math.min(100, feature.progress.percent))}%`,
              }}
            />
          </div>

          <div className="feat-controls-row">
            {canConfirm && (
              <button
                type="button"
                className="btn btn--primary btn--sm feat-touch-btn"
                disabled={busy}
                onClick={() =>
                  void runMutation(
                    () => confirmFeature(feature.id),
                    "Failed to confirm feature plan."
                  )
                }
              >
                Confirm Plan
              </button>
            )}

            {canReplan && (
              <button
                type="button"
                className="btn btn--sm feat-touch-btn"
                disabled={busy || isRunBusy}
                aria-expanded={showPlanNoteInput}
                onClick={() => setShowPlanNoteInput((prev) => !prev)}
              >
                Re-plan
              </button>
            )}

            {feature.confirmed && !isRunBusy && (
              <button
                type="button"
                className="btn btn--primary btn--sm feat-touch-btn"
                disabled={busy || !hasRunnableTasks}
                onClick={() =>
                  void runMutation(
                    () =>
                      runFeature(feature.id, {
                        advanceMode: feature.advanceMode,
                      }),
                    "Failed to start feature run."
                  )
                }
              >
                Run Feature
              </button>
            )}

            {showPause && (
              <button
                type="button"
                className="btn btn--sm feat-btn-warn feat-touch-btn"
                disabled={busy}
                onClick={() =>
                  void runMutation(
                    () => pauseFeature(feature.id),
                    "Failed to pause feature."
                  )
                }
              >
                Pause
              </button>
            )}

            {showResume && (
              <button
                type="button"
                className="btn btn--primary btn--sm feat-touch-btn"
                disabled={busy}
                onClick={() =>
                  void runMutation(
                    () => resumeFeature(feature.id),
                    "Failed to resume feature."
                  )
                }
              >
                Resume
              </button>
            )}

            {showCancel && (
              <button
                type="button"
                className="btn btn--danger btn--sm feat-touch-btn"
                disabled={busy}
                onClick={() =>
                  setConfirmModal({
                    kind: "cancel_run",
                    feature,
                    stopActiveSession: false,
                  })
                }
              >
                Cancel
              </button>
            )}

            {showDelete && (
              <button
                type="button"
                className="btn btn--danger btn--sm feat-touch-btn"
                disabled={busy}
                onClick={() =>
                  setConfirmModal({ kind: "delete_feature", feature })
                }
              >
                Delete
              </button>
            )}
          </div>

          {canReplan && showPlanNoteInput && (
            <div className="feat-inline-panel">
              <label className="field-label" htmlFor={`feat-plan-note-${feature.id}`}>
                Re-plan instructions (optional)
              </label>
              <textarea
                id={`feat-plan-note-${feature.id}`}
                className="text-area"
                rows={2}
                placeholder="e.g. Split backend task and separate unit tests..."
                value={planNote}
                disabled={busy}
                onChange={(e) => setPlanNote(e.target.value)}
              />
              <div className="feat-inline-actions">
                <button
                  type="button"
                  className="btn btn--sm feat-touch-btn"
                  disabled={busy}
                  onClick={() => {
                    setShowPlanNoteInput(false);
                    setPlanNote("");
                  }}
                >
                  Close
                </button>
                <button
                  type="button"
                  className="btn btn--primary btn--sm feat-touch-btn"
                  disabled={busy || isRunBusy}
                  onClick={() =>
                    void runMutation(
                      () =>
                        planFeature(
                          feature.id,
                          planNote.trim()
                            ? { note: planNote.trim() }
                            : undefined
                        ),
                      "Failed to restart AI planning.",
                      () => {
                        setShowPlanNoteInput(false);
                        setPlanNote("");
                      }
                    )
                  }
                >
                  Send Re-plan
                </button>
              </div>
            </div>
          )}
        </section>

        <section className="feat-card feat-settings-card" aria-label="Feature Settings">
          <div className="feat-settings-row">
            <span className="field-label">Mode:</span>
            <div
              className="feat-segmented feat-segmented--compact"
              role="radiogroup"
              aria-label="Feature task advance mode"
            >
              <button
                type="button"
                role="radio"
                aria-checked={feature.advanceMode === "auto"}
                className={`feat-segmented-btn ${
                  feature.advanceMode === "auto"
                    ? "feat-segmented-btn--active"
                    : ""
                }`}
                disabled={busy}
                onClick={() => handleAdvanceModeChange("auto")}
              >
                Auto
              </button>
              <button
                type="button"
                role="radio"
                aria-checked={feature.advanceMode === "confirm"}
                className={`feat-segmented-btn ${
                  feature.advanceMode === "confirm"
                    ? "feat-segmented-btn--active"
                    : ""
                }`}
                disabled={busy}
                onClick={() => handleAdvanceModeChange("confirm")}
              >
                Confirm each task
              </button>
            </div>
          </div>

          <p
            className="feat-muted-hint"
            style={{
              fontSize: 12,
              color: isRunBusy ? "var(--accent-amber-ink)" : undefined,
            }}
          >
            {isRunBusy
              ? "Mode changes apply to new workflow runs only; the active run keeps its existing checkpoints."
              : "Confirm pauses after each task for review; Auto runs tasks continuously. Auto-Approve controls agent permissions separately."}
          </p>

          <div className="feat-form-grid">
            <div className="field-group">
              <label className="field-label" htmlFor="feat-detail-agent">
                Default Agent
              </label>
              <select
                id="feat-detail-agent"
                className="select-input feat-compact-select"
                value={feature.defaultAgent}
                disabled={busy || isRunBusy}
                onChange={(e) =>
                  void runMutation(
                    () =>
                      updateFeature(feature.id, {
                        defaultAgent: e.target.value as AgentType,
                        defaultModel: "",
                      }),
                    "Failed to update default agent."
                  )
                }
              >
                {renderAgentOptions(feature.defaultAgent)}
              </select>
            </div>

            <div className="field-group">
              <label className="field-label" htmlFor="feat-detail-model">
                Default Model
              </label>
              <select
                id="feat-detail-model"
                className="select-input feat-compact-select"
                value={feature.defaultModel ?? ""}
                disabled={busy || isRunBusy}
                onChange={(e) =>
                  void runMutation(
                    () =>
                      updateFeature(feature.id, {
                        defaultModel: e.target.value,
                      }),
                    "Failed to update default model."
                  )
                }
              >
                <option value="">
                  {defaultModelId && feature.defaultAgent === "antigravity"
                    ? `Default (${defaultModelId})`
                    : "System default"}
                </option>
                {feature.defaultModel &&
                  !featureModels.some((m) => m.id === feature.defaultModel) && (
                    <option value={feature.defaultModel}>
                      {feature.defaultModel}
                    </option>
                  )}
                {featureModels.map((m) => (
                  <option key={m.id} value={m.id}>
                    {formatModelOptionLabel(m)}
                  </option>
                ))}
              </select>
            </div>
          </div>

          <div className="feat-auto-approve-row">
            <div className="option-main">
              <span className="option-name">Auto-Approve</span>
              <span className="option-desc">
                Automatically approve permissions for runs in this feature
              </span>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={feature.autoApprove}
              aria-label="Auto-Approve for Feature"
              className={`toggle-switch ${
                feature.autoApprove ? "toggle-switch--on" : ""
              }`}
              disabled={busy}
              onClick={() =>
                void runMutation(
                  () =>
                    updateFeature(feature.id, {
                      autoApprove: !feature.autoApprove,
                    }),
                  "Failed to update Auto-Approve."
                )
              }
            >
              <span className="toggle-knob" />
            </button>
          </div>
        </section>

        <section
          className="feat-card feat-settings-card"
          aria-label="Orchestrator Policy"
        >
          <div className="feat-card-head" style={{ alignItems: "center" }}>
            <h3 className="feat-section-title">Orchestrator Policy</h3>
            <span className="feat-meta-text">
              Max {policy.maxConcurrency} parallel
            </span>
          </div>

          <div className="field-group">
            <span className="field-label">Autonomy Level</span>
            <div
              className="feat-segmented"
              style={{ gridTemplateColumns: "repeat(3, minmax(0, 1fr))" }}
              role="radiogroup"
              aria-label="Orchestrator autonomy level"
            >
              {AUTONOMY_LEVEL_OPTIONS.map((opt) => (
                <button
                  key={opt.value}
                  type="button"
                  role="radio"
                  aria-checked={policy.autonomyLevel === opt.value}
                  className={`feat-segmented-btn ${
                    policy.autonomyLevel === opt.value
                      ? "feat-segmented-btn--active"
                      : ""
                  }`}
                  disabled={busy}
                  onClick={() => {
                    if (policy.autonomyLevel === opt.value) return;
                    void handlePolicyMutation(feature.id, {
                      ...policy,
                      autonomyLevel: opt.value as AutonomyLevel,
                    });
                  }}
                >
                  {opt.shortLabel}
                </button>
              ))}
            </div>
            <p className="feat-muted-hint" style={{ fontSize: 12 }}>
              {autonomyLevelDescription(policy.autonomyLevel)}
            </p>
          </div>

          <div className="feat-form-grid">
            <div className="field-group">
              <label className="field-label" htmlFor="feat-policy-failure">
                Failure policy
              </label>
              <select
                id="feat-policy-failure"
                className="select-input feat-compact-select"
                value={policy.failurePolicy}
                disabled={busy}
                onChange={(e) =>
                  void handlePolicyMutation(feature.id, {
                    ...policy,
                    failurePolicy: e.target.value as FailurePolicy,
                  })
                }
              >
                <option value="continue_independent">
                  Continue independent branches
                </option>
                <option value="fail_fast">Fail fast</option>
              </select>
            </div>

            <div className="field-group">
              <label className="field-label" htmlFor="feat-policy-concurrency">
                Max parallel tasks
              </label>
              <select
                id="feat-policy-concurrency"
                className="select-input feat-compact-select"
                value={String(policy.maxConcurrency)}
                disabled={busy}
                onChange={(e) =>
                  void handlePolicyMutation(feature.id, {
                    ...policy,
                    maxConcurrency: Number(e.target.value),
                  })
                }
              >
                {[1, 2, 3, 4, 5, 6].map((n) => (
                  <option key={n} value={String(n)}>
                    {n} task
                  </option>
                ))}
              </select>
            </div>
          </div>

          <div className="feat-auto-approve-row">
            <div className="option-main">
              <span className="option-name">AI Review</span>
              <span className="option-desc">
                Automatically run AI review after waves complete
              </span>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={policy.enableAiReview}
              aria-label="Enable AI Review after execution"
              className={`toggle-switch ${
                policy.enableAiReview ? "toggle-switch--on" : ""
              }`}
              disabled={busy}
              onClick={() =>
                void handlePolicyMutation(feature.id, {
                  ...policy,
                  enableAiReview: !policy.enableAiReview,
                })
              }
            >
              <span className="toggle-knob" />
            </button>
          </div>
        </section>

        {(evaluationReport || featureBranch || orderedTasks.length > 0) && (
          <section
            className="feat-card"
            aria-label="Evaluation result and Merge"
            style={{ gap: 10 }}
          >
            <div className="feat-card-head" style={{ alignItems: "center" }}>
              <h3 className="feat-section-title">Evaluate Result</h3>
              {featureBranch && (
                <span className="feat-meta-badge mono">
                  {featureBranch}
                  {baseBranch ? ` → ${baseBranch}` : ""}
                </span>
              )}
            </div>

            {evaluationReport ? (
              <pre className="feat-code-box">{evaluationReport}</pre>
            ) : (
              <p className="feat-muted-hint" style={{ fontSize: 12.5 }}>
                No evaluation report yet. You can save as a template or merge
                the branch when ready.
              </p>
            )}

            {mergeMessage && (
              <div
                style={{
                  padding: "8px 10px",
                  borderRadius: 10,
                  background: "var(--status-positive-surface)",
                  border: "1px solid var(--status-positive-border)",
                  color: "var(--status-positive-ink)",
                  fontSize: 12.5,
                }}
                role="status"
              >
                {mergeMessage}
              </div>
            )}

            {templateSavedMessage && (
              <div
                style={{
                  padding: "8px 10px",
                  borderRadius: 10,
                  background: "var(--status-positive-surface)",
                  border: "1px solid var(--status-positive-border)",
                  color: "var(--status-positive-ink)",
                  fontSize: 12.5,
                }}
                role="status"
              >
                {templateSavedMessage}
              </div>
            )}

            {mergeError && (
              <div
                className="banner banner--error"
                style={{ margin: 0, flexDirection: "column", gap: 6 }}
                role="alert"
              >
                <span>{mergeError}</span>
                {mergeConflict && (
                  <div
                    style={{
                      display: "flex",
                      flexDirection: "column",
                      gap: 4,
                      fontSize: 12,
                    }}
                  >
                    <div className="feat-meta-row">
                      <span className="feat-pill feat-pill--task-failed">
                        {mergeConflict.isMinor
                          ? "Minor conflict"
                          : "Manual resolution required"}
                      </span>
                      {mergeConflict.hasBinary && (
                        <span className="feat-meta-badge">Binary file(s)</span>
                      )}
                      {mergeConflict.hasDeleteModify && (
                        <span className="feat-meta-badge">
                          Delete/modify conflict
                        </span>
                      )}
                    </div>
                    {mergeConflict.files.length > 0 && (
                      <span className="mono" style={{ wordBreak: "break-word" }}>
                        Files: {mergeConflict.files.join(", ")}
                      </span>
                    )}
                    <div style={{ marginTop: 4 }}>
                      <button
                        type="button"
                        className="btn btn--sm btn--primary feat-touch-btn"
                        disabled={busy}
                        onClick={() => void handleResolveMergeConflict(feature)}
                      >
                        Resolve with Agent
                      </button>
                    </div>
                  </div>
                )}
              </div>
            )}

            <div className="feat-controls-row">
              {featureBranch && (
                <button
                  type="button"
                  className="btn btn--sm feat-touch-btn"
                  disabled={aggDiffLoading}
                  aria-expanded={aggDiffOpen}
                  onClick={() => void handleToggleAggregateDiff(feature)}
                >
                  {aggDiffOpen ? "Hide aggregate diff" : "View aggregate diff"}
                </button>
              )}
              {featureBranch && (
                <button
                  type="button"
                  className="btn btn--primary btn--sm feat-touch-btn"
                  disabled={busy || isRunBusy}
                  onClick={() => void handleMergeFeature(feature)}
                >
                  Merge
                </button>
              )}
              <button
                type="button"
                className="btn btn--sm feat-touch-btn"
                disabled={busy}
                aria-expanded={showExportTemplateInput}
                onClick={() => {
                  setTemplateSavedMessage(null);
                  setShowExportTemplateInput((prev) => {
                    const next = !prev;
                    if (next && !templateName.trim()) {
                      setTemplateName(feature.title);
                    }
                    return next;
                  });
                }}
              >
                Save Template
              </button>
            </div>
            {aggDiffOpen && (
              <div className="feat-eval-report">
                {aggDiffLoading && (
                  <p className="feat-muted-text">
                    Loading unified diff between base branch and feature branch...
                  </p>
                )}
                {!aggDiffLoading && aggDiffError && (
                  <p className="feat-error-text">{aggDiffError}</p>
                )}
                {!aggDiffLoading && !aggDiffError && aggDiff && (
                  <>
                    <div className="feat-muted-text">
                      {aggDiff.baseBranch}..{aggDiff.featureBranch} ·{" "}
                      {aggDiff.fileCount} files · +{aggDiff.additions} / -
                      {aggDiff.deletions}
                    </div>
                    <pre
                      style={{
                        maxHeight: 280,
                        overflow: "auto",
                        fontSize: 11,
                        marginTop: 6,
                        whiteSpace: "pre",
                      }}
                    >
                      {aggDiff.diff.trim()
                        ? aggDiff.diff
                        : "No differences between the two branches."}
                    </pre>
                  </>
                )}
              </div>
            )}

            {showExportTemplateInput && (
              <div className="feat-inline-panel">
                <label
                  className="field-label"
                  htmlFor={`feat-tpl-name-${feature.id}`}
                >
                  Workflow template name
                </label>
                <input
                  id={`feat-tpl-name-${feature.id}`}
                  type="text"
                  className="text-input"
                  placeholder="e.g. DAG refactor workflow..."
                  value={templateName}
                  disabled={busy}
                  onChange={(e) => setTemplateName(e.target.value)}
                />
                <div className="feat-inline-actions">
                  <button
                    type="button"
                    className="btn btn--sm feat-touch-btn"
                    disabled={busy}
                    onClick={() => {
                      setShowExportTemplateInput(false);
                      setTemplateName("");
                    }}
                  >
                    Close
                  </button>
                  <button
                    type="button"
                    className="btn btn--primary btn--sm feat-touch-btn"
                    disabled={busy || !templateName.trim()}
                    onClick={() => void handleExportTemplate(feature)}
                  >
                    Confirm Save
                  </button>
                </div>
              </div>
            )}
          </section>
        )}

        <section className="feat-card feat-req-card">
          <div className="feat-card-head">
            <h3 className="feat-section-title">Original Requirement</h3>
            <button
              type="button"
              className="inline-link-btn feat-link-touch"
              aria-expanded={reqExpanded}
              onClick={() => setReqExpanded((prev) => !prev)}
            >
              {reqExpanded ? "Collapse" : "Show full"}
            </button>
          </div>

          <p
            className={`feat-req-text ${
              reqExpanded ? "" : "feat-req-text--clamped"
            }`}
          >
            {feature.requirement}
          </p>

          {feature.planError?.trim() && (
            <div
              className="banner banner--error"
              style={{ margin: 0 }}
              role="alert"
            >
              <span>Planning error: {feature.planError}</span>
            </div>
          )}

          {feature.planningSessionId?.trim() && (
            <div>
              <button
                type="button"
                className="btn btn--sm feat-touch-btn"
                onClick={() => onOpenSession(feature.planningSessionId!)}
              >
                Open planning session →
              </button>
            </div>
          )}
        </section>

        <section className="feat-tasks-section" aria-label="Tasks">
          <div
            className="feat-tasks-header"
            style={{ flexWrap: "wrap", rowGap: 8 }}
          >
            <div className="feat-tasks-heading">
              <h3 className="feat-section-title">Tasks</h3>
              <span className="feat-count-badge">{orderedTasks.length}</span>
            </div>
            <div className="feat-controls-row">
              {orderedTasks.length > 0 && (
                <div
                  className="feat-segmented feat-segmented--compact"
                  style={{ flex: "0 0 auto", minWidth: 118 }}
                  role="radiogroup"
                  aria-label="Task display mode"
                >
                  <button
                    type="button"
                    role="radio"
                    aria-checked={taskViewMode === "wave"}
                    className={`feat-segmented-btn ${
                      taskViewMode === "wave"
                        ? "feat-segmented-btn--active"
                        : ""
                    }`}
                    style={{ minHeight: 30, padding: "2px 8px", fontSize: 12 }}
                    onClick={() => setTaskViewMode("wave")}
                  >
                    Wave
                  </button>
                  <button
                    type="button"
                    role="radio"
                    aria-checked={taskViewMode === "list"}
                    className={`feat-segmented-btn ${
                      taskViewMode === "list"
                        ? "feat-segmented-btn--active"
                        : ""
                    }`}
                    style={{ minHeight: 30, padding: "2px 8px", fontSize: 12 }}
                    onClick={() => setTaskViewMode("list")}
                  >
                    List
                  </button>
                </div>
              )}
              <button
                type="button"
                className="btn btn--sm feat-touch-btn"
                disabled={busy || isPlanning}
                onClick={openAddTaskEditor}
              >
                + Add Task
              </button>
            </div>
          </div>

          {orderedTasks.length === 0 ? (
            <div className="empty-state feat-empty-compact">
              <p className="empty-state-title">No tasks yet</p>
              <p className="empty-state-desc">
                {isPlanning
                  ? "AI is analyzing the requirement and generating tasks..."
                  : "Tap \"+ Add Task\" or \"Re-plan\" to build a plan."}
              </p>
            </div>
          ) : taskViewMode === "wave" ? (
            <div className="feat-task-list">
              {waves.map((waveIndices, waveIdx) => {
                const waveDoingCount = waveIndices.filter(
                  (taskIdx) => orderedTasks[taskIdx]?.status === "doing"
                ).length;
                const isParallelWave = waveIndices.length > 1;
                const isParallelRunning = waveDoingCount >= 2;
                return (
                  <div
                    key={`wave-${waveIdx}`}
                    style={{
                      display: "flex",
                      flexDirection: "column",
                      gap: 8,
                      padding: 10,
                      borderRadius: 14,
                      background: "var(--bg-surface)",
                      border: isParallelRunning
                        ? "1px solid var(--accent-primary-border)"
                        : "1px solid var(--border-hairline)",
                    }}
                  >
                    <div
                      className="feat-card-head"
                      style={{ alignItems: "center" }}
                    >
                      <div className="feat-meta-row">
                        <span
                          className="feat-section-title"
                          style={{ fontSize: 12.5 }}
                        >
                          Wave {waveIdx + 1}
                        </span>
                        <span className="feat-count-badge">
                          {waveIndices.length} task
                        </span>
                        {isParallelWave && !isParallelRunning && (
                          <span className="feat-meta-badge">Parallel</span>
                        )}
                      </div>
                      {isParallelRunning ? (
                        <span className="feat-pill feat-pill--running">
                          Running in parallel ({waveDoingCount})
                        </span>
                      ) : (
                        waveDoingCount === 1 && (
                          <span className="feat-pill feat-pill--running">
                            Running
                          </span>
                        )
                      )}
                    </div>
                    <div className="feat-task-list" style={{ gap: 8 }}>
                      {waveIndices.map((taskIdx) => {
                        const task = orderedTasks[taskIdx];
                        if (!task) return null;
                        return renderTaskCard(task, taskIdx);
                      })}
                    </div>
                  </div>
                );
              })}
            </div>
          ) : (
            <div className="feat-task-list">
              {orderedTasks.map((task, idx) => renderTaskCard(task, idx))}
            </div>
          )}
        </section>
      </div>
    );
  };

  return (
    <>
      <header className="detail-header">
        <div className="detail-header-top">
          <button
            type="button"
            className="icon-btn"
            aria-label={
              selectedFeatureId !== null
                ? "Back to Features"
                : "Back to sessions"
            }
            onClick={() =>
              selectedFeatureId !== null
                ? onSelectFeature(null)
                : onBackToInbox()
            }
          >
            ←
          </button>

          <div className="detail-title-group">
            <span className="detail-title feat-header-title">
              <span>Features</span>
              {badgeCounts.activeCount > 0 && (
                <span className="feat-header-badge">
                  {badgeCounts.activeCount}
                </span>
              )}
            </span>
            <span className="detail-subtitle">
              <span>{features.length} feature</span>
              {badgeCounts.waitingConfirmCount > 0 && (
                <>
                  <span>·</span>
                  <span>{badgeCounts.waitingConfirmCount} awaiting approval</span>
                </>
              )}
            </span>
          </div>

          <div className="header-actions">
            <button
              type="button"
              className="btn btn--primary btn--sm feat-touch-btn feat-create-btn"
              onClick={() => setCreateSheetOpen(true)}
            >
              + New
            </button>
            <button
              type="button"
              className="icon-btn feat-refresh-btn"
              aria-label="Refresh Features"
              disabled={loading || busy}
              onClick={() => void onRefresh()}
            >
              ↻
            </button>
          </div>
        </div>
      </header>

      {loadError && (
        <div className="banner banner--error" role="alert">
          <div
            style={{
              display: "flex",
              flexDirection: "column",
              gap: 8,
              flex: 1,
              minWidth: 0,
            }}
          >
            <span>{loadError}</span>
            <div>
              <button
                type="button"
                className="btn btn--sm feat-touch-btn"
                disabled={loading || busy}
                onClick={() => void onRefresh()}
              >
                Retry
              </button>
            </div>
          </div>
          {onDismissLoadError && (
            <button
              type="button"
              className="banner-dismiss"
              aria-label="Dismiss load error"
              onClick={onDismissLoadError}
            >
              ×
            </button>
          )}
        </div>
      )}

      {error && (
        <div className="banner banner--error" role="alert">
          <span>{error}</span>
          <button
            type="button"
            className="banner-dismiss"
            aria-label="Dismiss error"
            onClick={() => setError(null)}
          >
            ×
          </button>
        </div>
      )}

      {selectedFeatureId === null && (
        <div className="inbox-controls feat-filters">
          <select
            aria-label="Filter by project"
            className="select-input feat-project-select"
            value={projectFilter}
            onChange={(e) => setProjectFilter(e.target.value)}
          >
            <option value="">All projects</option>
            {projects.map((proj) => (
              <option key={proj.id || proj.path} value={proj.path}>
                {proj.name || proj.path}
              </option>
            ))}
          </select>

          <div
            className="chip-row feat-status-chips"
            role="group"
            aria-label="Filter by feature status"
          >
            {STATUS_FILTER_OPTIONS.map((opt) => (
              <button
                key={opt.value}
                type="button"
                className={`chip ${
                  statusFilter === opt.value ? "chip--active" : ""
                }`}
                onClick={() => setStatusFilter(opt.value)}
              >
                {opt.label}
              </button>
            ))}
          </div>
        </div>
      )}

      <main className="scroll-area feat-scroll-area">
        {selectedFeatureId !== null ? (
          selectedFeature ? (
            renderDetailView(selectedFeature)
          ) : loading ? (
            <div className="empty-state">
              <p className="empty-state-title">Loading Feature...</p>
            </div>
          ) : loadError ? (
            <div className="empty-state">
              <p className="empty-state-title">Failed to load Feature.</p>
              <p className="empty-state-desc">{loadError}</p>
              <div className="feat-controls-row" style={{ justifyContent: "center" }}>
                <button
                  type="button"
                  className="btn btn--primary btn--sm feat-touch-btn"
                  disabled={loading || busy}
                  onClick={() => void onRefresh()}
                >
                  Retry
                </button>
                <button
                  type="button"
                  className="btn btn--sm feat-touch-btn"
                  onClick={() => onSelectFeature(null)}
                >
                  ← Features list
                </button>
              </div>
            </div>
          ) : (
            <div className="empty-state">
              <p className="empty-state-title">Feature not found.</p>
              <p className="empty-state-desc">
                This feature may have been deleted or the notification link is
                no longer valid.
              </p>
              <button
                type="button"
                className="btn btn--sm feat-touch-btn"
                onClick={() => onSelectFeature(null)}
              >
                ← Back to Features
              </button>
            </div>
          )
        ) : (
          <div className="feat-list-stack">
            {banners.length > 0 && (
              <section
                className="feat-banners"
                aria-label="Active Features"
              >
                {banners.map((banner) => (
                  <article
                    key={banner.featureId}
                    className={`feat-banner feat-banner--${banner.status}`}
                  >
                    <button
                      type="button"
                      className="feat-banner-main"
                      onClick={() => onSelectFeature(banner.featureId)}
                    >
                      <div className="feat-card-head">
                        <span className="feat-card-title">{banner.title}</span>
                        <span className={`feat-pill feat-pill--${banner.status}`}>
                          {featureStatusLabel(banner.status)}
                        </span>
                      </div>

                      <div className="feat-meta-row">
                        {banner.projectName && (
                          <span className="project-tag">
                            {banner.projectName}
                          </span>
                        )}
                        {banner.currentTaskTitle && (
                          <span className="feat-banner-task">
                            {banner.currentTaskTitle}
                          </span>
                        )}
                      </div>

                      <div className="feat-banner-progress">
                        <div className="feat-progress-track">
                          <div
                            className="feat-progress-fill"
                            style={{
                              width: `${Math.max(0, Math.min(100, banner.percent))}%`,
                            }}
                          />
                        </div>
                        <span className="feat-meta-text feat-progress-label">
                          {banner.doneTasks}/{banner.totalTasks} ({banner.percent}
                          %)
                        </span>
                      </div>
                    </button>

                    <div className="feat-controls-row">
                      {banner.canConfirm && (
                        <button
                          type="button"
                          className="btn btn--primary btn--sm feat-touch-btn"
                          onClick={() => onSelectFeature(banner.featureId)}
                        >
                          Confirm
                        </button>
                      )}
                      {banner.latestSessionId && (
                        <button
                          type="button"
                          className="btn btn--sm feat-touch-btn"
                          onClick={() => onOpenSession(banner.latestSessionId!)}
                        >
                          Open Chat
                        </button>
                      )}
                      {banner.canPause && (
                        <button
                          type="button"
                          className="btn btn--sm feat-btn-warn feat-touch-btn"
                          disabled={busy}
                          onClick={() =>
                            void runMutation(
                              () => pauseFeature(banner.featureId),
                              "Failed to pause feature."
                            )
                          }
                        >
                          Pause
                        </button>
                      )}
                      {banner.canResume && (
                        <button
                          type="button"
                          className="btn btn--primary btn--sm feat-touch-btn"
                          disabled={busy}
                          onClick={() =>
                            void runMutation(
                              () => resumeFeature(banner.featureId),
                              "Failed to resume feature."
                            )
                          }
                        >
                          Resume
                        </button>
                      )}
                    </div>
                  </article>
                ))}
              </section>
            )}

            {filteredFeatures.length === 0 ? (
              <div className="empty-state">
                <p className="empty-state-title">
                  {features.length === 0
                    ? "No features yet"
                    : "No features match the current filter"}
                </p>
                <p className="empty-state-desc">
                  {features.length === 0
                    ? "Create a feature so AI can break your requirement into tasks and run them automatically."
                    : "Try switching the project or status filter."}
                </p>
                <button
                  type="button"
                  className="btn btn--primary btn--sm feat-touch-btn"
                  onClick={() => setCreateSheetOpen(true)}
                >
                  + Create First Feature
                </button>
              </div>
            ) : (
              filteredFeatures.map((feature) => {
                const showCurrentTask =
                  (feature.progress.status === "running" ||
                    feature.progress.status === "waiting_confirm" ||
                    feature.progress.status === "paused") &&
                  Boolean(feature.progress.currentTaskTitle?.trim());

                return (
                  <button
                    key={feature.id}
                    type="button"
                    className={`feat-card feat-list-card ${
                      feature.progress.status === "waiting_confirm"
                        ? "feat-list-card--waiting"
                        : ""
                    }`}
                    onClick={() => onSelectFeature(feature.id)}
                  >
                    <div className="feat-card-head">
                      <span className="feat-card-title">{feature.title}</span>
                      <span
                        className={`feat-pill feat-pill--${feature.progress.status}`}
                      >
                        {featureStatusLabel(feature.progress.status)}
                      </span>
                    </div>

                    <div className="feat-meta-row">
                      {feature.projectName && (
                        <span className="project-tag">
                          {feature.projectName}
                        </span>
                      )}
                      <span className="feat-meta-text">
                        {feature.progress.doneTasks}/
                        {feature.progress.totalTasks} ·{" "}
                        {feature.progress.percent}%
                      </span>
                    </div>

                    <div className="feat-progress-track">
                      <div
                        className="feat-progress-fill"
                        style={{
                          width: `${Math.max(0, Math.min(100, feature.progress.percent))}%`,
                        }}
                      />
                    </div>

                    {showCurrentTask && (
                      <div className="feat-card-subtitle">
                        Current: {feature.progress.currentTaskTitle}
                      </div>
                    )}
                  </button>
                );
              })
            )}
          </div>
        )}
      </main>

      <FeatureCreateSheet
        open={createSheetOpen}
        projects={projects}
        defaultWorkspacePath={projectFilter || undefined}
        availableModels={availableModels}
        defaultModelId={defaultModelId}
        modelsCatalog={modelsCatalog}
        codingAgentSettings={codingAgentSettings}
        workflowTemplates={workflowTemplates}
        onClose={() => setCreateSheetOpen(false)}
        onCreated={(created) => {
          onFeatureUpserted?.(created);
          onSelectFeature(created.id);
          void onRefresh();
        }}
        onWarning={(msg) => setError(msg)}
      />

      {renderTaskEditorSheet()}

      {confirmModal && selectedFeature !== null && (
        <div
          className="sheet-backdrop"
          onClick={(e) => {
            if (e.target === e.currentTarget && !busy) {
              setConfirmModal(null);
            }
          }}
        >
          <div
            className="sheet"
            role="alertdialog"
            aria-modal="true"
            aria-label={
              confirmModal.kind === "cancel_run"
                ? "Confirm cancel feature run"
                : confirmModal.kind === "delete_feature"
                  ? "Confirm delete feature"
                  : "Confirm delete task"
            }
          >
            <div className="sheet-handle" />
            <div className="sheet-header">
              <h3 className="sheet-title">
                {confirmModal.kind === "cancel_run"
                  ? "Cancel Feature Run?"
                  : confirmModal.kind === "delete_feature"
                    ? "Delete Feature?"
                    : "Delete Task?"}
              </h3>
              <button
                type="button"
                className="icon-btn"
                aria-label="Close"
                disabled={busy}
                onClick={() => setConfirmModal(null)}
              >
                ×
              </button>
            </div>

            <div className="sheet-body">
              {confirmModal.kind === "cancel_run" ? (
                <>
                  <p className="feat-muted-hint">
                    The current run of{" "}
                    <strong>"{confirmModal.feature.title}"</strong> will be
                    stopped.
                  </p>
                  <div className="setting-card">
                    <div className="option-main">
                      <span className="option-name">
                        Stop active agent session
                      </span>
                      <span className="option-desc">
                        Send a stop command to the current session if the agent
                        is still running.
                      </span>
                    </div>
                    <button
                      type="button"
                      role="switch"
                      aria-checked={confirmModal.stopActiveSession}
                      aria-label="Stop active agent session"
                      className={`toggle-switch ${
                        confirmModal.stopActiveSession
                          ? "toggle-switch--on"
                          : ""
                      }`}
                      disabled={busy}
                      onClick={() =>
                        setConfirmModal((prev) =>
                          prev && prev.kind === "cancel_run"
                            ? {
                                ...prev,
                                stopActiveSession: !prev.stopActiveSession,
                              }
                            : prev
                        )
                      }
                    >
                      <span className="toggle-knob" />
                    </button>
                  </div>
                </>
              ) : confirmModal.kind === "delete_feature" ? (
                <p className="feat-muted-hint">
                  Delete feature{" "}
                  <strong>"{confirmModal.feature.title}"</strong>? Linked chat
                  sessions will be kept.
                </p>
              ) : (
                <p className="feat-muted-hint">
                  Delete task <strong>"{confirmModal.task.title}"</strong> from
                  this feature?
                </p>
              )}

              <div className="action-btn-row">
                <button
                  type="button"
                  className="btn"
                  disabled={busy}
                  onClick={() => setConfirmModal(null)}
                >
                  Back
                </button>
                <button
                  type="button"
                  className="btn btn--danger"
                  disabled={busy}
                  onClick={() => void handleConfirmModalSubmit()}
                >
                  {busy
                    ? "Processing..."
                    : confirmModal.kind === "cancel_run"
                      ? "Cancel Run"
                      : "Delete"}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}
    </>
  );
}
