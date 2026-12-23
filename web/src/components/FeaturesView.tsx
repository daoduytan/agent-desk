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
  MAX_TASK_TITLE_CHARS,
  activeCheckpointReviewTaskId,
  activeFeatureBanners,
  canCancelFeature,
  canEditTaskStatusRow,
  canPauseFeature,
  canResumeFeature,
  canRunTaskRow,
  computeFeatureBadgeCounts,
  computeReorderedTaskIds,
  featureStatusLabel,
  featureTaskStatusLabel,
  filterFeatures,
  validateTaskDraft,
  type FeatureStatusFilter,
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
  { value: "all", label: "Tất cả" },
  { value: "active", label: "Đang chạy" },
  { value: "draft", label: "Nháp" },
  { value: "done", label: "Hoàn thành" },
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

export function FeaturesView({
  features,
  selectedFeatureId,
  projects,
  availableModels = [],
  defaultModelId = null,
  modelsCatalog = null,
  codingAgentSettings = null,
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
    setReqExpanded(false);
    setPlanNote("");
    setShowPlanNoteInput(false);
    setCheckpointNote("");
    setTaskEditor(null);
    setExpandedTaskIds({});
    setConfirmModal(null);
  }, [selectedFeatureId]);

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
          ? "Không thể thêm task mới."
          : "Không thể cập nhật task."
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
      setError(formatApiError(err, "Thao tác thất bại."));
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
            {agentDisplayName(currentAgent)} (đang tắt)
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
            taskEditor.mode === "add" ? "Thêm task mới" : "Chỉnh sửa task"
          }
        >
          <div className="sheet-handle" />
          <div className="sheet-header">
            <h3 className="sheet-title">
              {taskEditor.mode === "add" ? "Thêm task mới" : "Chỉnh sửa task"}
            </h3>
            <button
              type="button"
              className="icon-btn"
              aria-label="Đóng"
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
                  Tiêu đề task *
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
                placeholder="Ví dụ: Thiết kế schema SQLite cho thông báo..."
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
                Mô tả chi tiết
              </label>
              <textarea
                id="feat-task-desc"
                className="text-area"
                rows={3}
                placeholder="Hướng dẫn triển khai, tệp liên quan hoặc ràng buộc..."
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
                Tiêu chí hoàn thành (mỗi dòng một tiêu chí)
              </label>
              <textarea
                id="feat-task-criteria"
                className="text-area"
                rows={3}
                placeholder={"API trả về 200 kèm JSON hợp lệ\nUnit test đi qua"}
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
                  Agent riêng (tùy chọn)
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
                    Theo Feature ({agentDisplayName(selectedFeature.defaultAgent)})
                  </option>
                  {renderAgentOptions(taskEditor.agentType || null)}
                </select>
              </div>

              <div className="field-group">
                <label className="field-label" htmlFor="feat-task-model">
                  Model riêng (tùy chọn)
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
                      ? `Theo Feature (${selectedFeature.defaultModel})`
                      : "Mặc định hệ thống"}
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
                Hủy
              </button>
              <button
                type="submit"
                className="btn btn--primary"
                disabled={busy || titleTooLong}
              >
                {busy
                  ? "Đang lưu..."
                  : taskEditor.mode === "add"
                    ? "Thêm task"
                    : "Lưu thay đổi"}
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
    const orderedTasks = [...feature.tasks].sort((a, b) => a.order - b.order);
    const featureModels = modelsForAgent(
      modelsCatalog,
      feature.defaultAgent,
      availableModels
    );

    const handleAdvanceModeChange = (mode: FeatureAdvanceMode) => {
      if (busy || feature.advanceMode === mode) return;
      void runMutation(
        () => updateFeature(feature.id, { advanceMode: mode }),
        "Không thể cập nhật chế độ chạy."
      );
    };

    const handleUpdateTaskStatus = (
      taskId: string,
      status: FeatureTaskStatus
    ) => {
      void runMutation(
        () => updateFeatureTask(feature.id, taskId, { status }),
        "Không thể cập nhật trạng thái task."
      );
    };

    const handleReorder = (taskId: string, direction: "up" | "down") => {
      const nextIds = computeReorderedTaskIds(orderedTasks, taskId, direction);
      if (!nextIds) return;
      void runMutation(
        () => reorderFeatureTasks(feature.id, nextIds),
        "Không thể sắp xếp lại thứ tự task."
      );
    };

    return (
      <div className="feat-detail-stack">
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
              <span className="feat-pill feat-pill--done">Tự duyệt: Bật</span>
            )}
          </div>

          <div
            className="feat-progress-track"
            role="progressbar"
            aria-valuenow={feature.progress.percent}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-label="Tiến độ Feature"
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
                    "Không thể xác nhận kế hoạch Feature."
                  )
                }
              >
                Xác nhận kế hoạch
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
                Phân tích lại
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
                    "Không thể bắt đầu chạy Feature."
                  )
                }
              >
                Chạy Feature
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
                    "Không thể tạm dừng Feature."
                  )
                }
              >
                Tạm dừng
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
                    "Không thể tiếp tục Feature."
                  )
                }
              >
                Tiếp tục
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
                Hủy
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
                Xóa
              </button>
            )}
          </div>

          {canReplan && showPlanNoteInput && (
            <div className="feat-inline-panel">
              <label className="field-label" htmlFor={`feat-plan-note-${feature.id}`}>
                Ghi chú hướng dẫn phân tích lại (tùy chọn)
              </label>
              <textarea
                id={`feat-plan-note-${feature.id}`}
                className="text-area"
                rows={2}
                placeholder="Ví dụ: Chia nhỏ task backend và tách riêng unit test..."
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
                  Đóng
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
                      "Không thể khởi chạy phân tích AI lại.",
                      () => {
                        setShowPlanNoteInput(false);
                        setPlanNote("");
                      }
                    )
                  }
                >
                  Gửi phân tích lại
                </button>
              </div>
            </div>
          )}
        </section>

        <section className="feat-card feat-settings-card" aria-label="Thiết lập Feature">
          <div className="feat-settings-row">
            <span className="field-label">Chế độ:</span>
            <div
              className="feat-segmented feat-segmented--compact"
              role="radiogroup"
              aria-label="Chế độ chuyển task của Feature"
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
                Tự động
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
                Xác nhận từng task
              </button>
            </div>
          </div>

          <div className="feat-form-grid">
            <div className="field-group">
              <label className="field-label" htmlFor="feat-detail-agent">
                Agent mặc định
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
                    "Không thể cập nhật agent mặc định."
                  )
                }
              >
                {renderAgentOptions(feature.defaultAgent)}
              </select>
            </div>

            <div className="field-group">
              <label className="field-label" htmlFor="feat-detail-model">
                Model mặc định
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
                    "Không thể cập nhật model mặc định."
                  )
                }
              >
                <option value="">
                  {defaultModelId && feature.defaultAgent === "antigravity"
                    ? `Mặc định (${defaultModelId})`
                    : "Mặc định hệ thống"}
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
                Tự động duyệt quyền trong các lượt chạy Feature này
              </span>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={feature.autoApprove}
              aria-label="Auto-Approve cho Feature"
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
                  "Không thể cập nhật Auto-Approve."
                )
              }
            >
              <span className="toggle-knob" />
            </button>
          </div>
        </section>

        <section className="feat-card feat-req-card">
          <div className="feat-card-head">
            <h3 className="feat-section-title">Yêu cầu gốc</h3>
            <button
              type="button"
              className="inline-link-btn feat-link-touch"
              aria-expanded={reqExpanded}
              onClick={() => setReqExpanded((prev) => !prev)}
            >
              {reqExpanded ? "Thu gọn" : "Xem đầy đủ"}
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
              <span>Lỗi phân tích: {feature.planError}</span>
            </div>
          )}

          {feature.planningSessionId?.trim() && (
            <div>
              <button
                type="button"
                className="btn btn--sm feat-touch-btn"
                onClick={() => onOpenSession(feature.planningSessionId!)}
              >
                Mở phiên phân tích →
              </button>
            </div>
          )}
        </section>

        <section className="feat-tasks-section" aria-label="Danh sách Task">
          <div className="feat-tasks-header">
            <div className="feat-tasks-heading">
              <h3 className="feat-section-title">Danh sách Task</h3>
              <span className="feat-count-badge">{orderedTasks.length}</span>
            </div>
            <button
              type="button"
              className="btn btn--sm feat-touch-btn"
              disabled={busy || isPlanning}
              onClick={openAddTaskEditor}
            >
              + Thêm task
            </button>
          </div>

          {orderedTasks.length === 0 ? (
            <div className="empty-state feat-empty-compact">
              <p className="empty-state-title">Chưa có task nào</p>
              <p className="empty-state-desc">
                {isPlanning
                  ? "AI đang phân tích yêu cầu và tạo danh sách task..."
                  : "Bấm \"+ Thêm task\" hoặc \"Phân tích lại\" để xây dựng kế hoạch."}
              </p>
            </div>
          ) : (
            <div className="feat-task-list">
              {orderedTasks.map((task, idx) => {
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
                const canMutateStatus = canEditTaskStatusRow(
                  busy,
                  isCheckpointTask
                );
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
                      <span
                        className={`feat-pill feat-pill--task-${task.status}`}
                      >
                        {featureTaskStatusLabel(task.status)}
                      </span>
                    </div>

                    {(taskAgent || task.model?.trim() || hasDetails) && (
                      <div className="feat-meta-row">
                        {taskAgent && (
                          <span className="feat-meta-badge">
                            {agentDisplayName(taskAgent)}
                          </span>
                        )}
                        {task.model?.trim() && (
                          <span className="feat-meta-badge mono">
                            {task.model}
                          </span>
                        )}
                        {hasDetails && (
                          <button
                            type="button"
                            className="inline-link-btn feat-link-touch"
                            aria-expanded={isExpanded}
                            onClick={() => toggleTaskExpanded(task.id)}
                          >
                            {isExpanded ? "Ẩn chi tiết ▾" : "Chi tiết ▸"}
                          </button>
                        )}
                      </div>
                    )}

                    {isExpanded && hasDetails && (
                      <div className="feat-task-details">
                        {task.description?.trim() && (
                          <p className="feat-task-desc">{task.description}</p>
                        )}
                        {(task.acceptanceCriteria?.length ?? 0) > 0 && (
                          <div className="feat-task-criteria">
                            <span className="field-label">
                              Tiêu chí hoàn thành
                            </span>
                            <ul>
                              {task.acceptanceCriteria!.map((criterion, ci) => (
                                <li key={`${task.id}-ac-${ci}`}>{criterion}</li>
                              ))}
                            </ul>
                          </div>
                        )}
                        {task.outputSummary?.trim() && (
                          <div className="feat-task-output">
                            <span className="field-label">Tóm tắt kết quả</span>
                            <pre className="feat-code-box">
                              {task.outputSummary}
                            </pre>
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
                          aria-label={`Di chuyển task ${idx + 1} lên`}
                          disabled={busy || idx === 0}
                          onClick={() => handleReorder(task.id, "up")}
                        >
                          ↑
                        </button>
                        <button
                          type="button"
                          className="btn btn--sm feat-touch-btn"
                          aria-label={`Di chuyển task ${idx + 1} xuống`}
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
                          Sửa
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
                          Xóa
                        </button>
                      </div>
                    ) : (
                      <>
                        {isCheckpointTask && (
                          <div
                            className="feat-checkpoint-card"
                            aria-label="Xác nhận kết quả task"
                          >
                            <div className="feat-checkpoint-head">
                              <span className="feat-pill feat-pill--waiting_confirm">
                                Chờ xác nhận checkpoint
                              </span>
                            </div>

                            <div className="field-group">
                              <label
                                className="field-label"
                                htmlFor={`feat-cp-note-${task.id}`}
                              >
                                Ghi chú duyệt / hướng dẫn chạy lại (tùy chọn)
                              </label>
                              <textarea
                                id={`feat-cp-note-${task.id}`}
                                className="text-area"
                                rows={2}
                                placeholder="Nhập phản hồi hoặc điều chỉnh cho agent..."
                                value={checkpointNote}
                                disabled={busy}
                                onChange={(e) =>
                                  setCheckpointNote(e.target.value)
                                }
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
                                        note:
                                          checkpointNote.trim() || undefined,
                                      }),
                                    "Không thể xác nhận tiếp tục.",
                                    () => setCheckpointNote("")
                                  )
                                }
                              >
                                Xác nhận &amp; Tiếp tục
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
                                        note:
                                          checkpointNote.trim() || undefined,
                                      }),
                                    "Không thể chạy lại task trên cùng phiên.",
                                    () => setCheckpointNote("")
                                  )
                                }
                              >
                                Chạy lại (cùng phiên)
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
                                        note:
                                          checkpointNote.trim() || undefined,
                                      }),
                                    "Không thể chạy lại task với phiên mới.",
                                    () => setCheckpointNote("")
                                  )
                                }
                              >
                                Chạy lại (phiên mới)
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
                                Hủy lượt chạy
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
                              onClick={() =>
                                handleUpdateTaskStatus(task.id, "done")
                              }
                            >
                              Đánh dấu xong
                            </button>
                            <button
                              type="button"
                              className="btn btn--sm feat-touch-btn"
                              disabled={busy || isRunBusy}
                              onClick={() =>
                                void runMutation(
                                  () => runFeatureTask(feature.id, task.id),
                                  "Không thể chạy lại task."
                                )
                              }
                            >
                              Chạy lại task
                            </button>
                            {task.latestSessionId?.trim() && (
                              <button
                                type="button"
                                className="btn btn--sm feat-touch-btn"
                                onClick={() =>
                                  onOpenSession(task.latestSessionId!)
                                }
                              >
                                Mở Chat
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
                                  disabled={
                                    !canRunTaskRow(busy, isRunBusy, task.status)
                                  }
                                  onClick={() =>
                                    void runMutation(
                                      () => runFeatureTask(feature.id, task.id),
                                      "Không thể chạy task."
                                    )
                                  }
                                >
                                  Chạy
                                </button>
                              )}

                            {task.latestSessionId?.trim() && (
                              <button
                                type="button"
                                className="btn btn--sm feat-touch-btn"
                                onClick={() =>
                                  onOpenSession(task.latestSessionId!)
                                }
                              >
                                Mở Chat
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
                                  Sửa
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
                                  Xóa
                                </button>
                              </>
                            )}
                          </div>
                        )}
                      </>
                    )}
                  </article>
                );
              })}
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
                ? "Quay lại danh sách Features"
                : "Quay lại danh sách phiên"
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
                  <span>{badgeCounts.waitingConfirmCount} chờ xác nhận</span>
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
              + Tạo mới
            </button>
            <button
              type="button"
              className="icon-btn feat-refresh-btn"
              aria-label="Làm mới Features"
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
                Thử lại
              </button>
            </div>
          </div>
          {onDismissLoadError && (
            <button
              type="button"
              className="banner-dismiss"
              aria-label="Đóng thông báo lỗi tải dữ liệu"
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
            aria-label="Đóng thông báo lỗi"
            onClick={() => setError(null)}
          >
            ×
          </button>
        </div>
      )}

      {selectedFeatureId === null && (
        <div className="inbox-controls feat-filters">
          <select
            aria-label="Lọc theo dự án"
            className="select-input feat-project-select"
            value={projectFilter}
            onChange={(e) => setProjectFilter(e.target.value)}
          >
            <option value="">Tất cả dự án</option>
            {projects.map((proj) => (
              <option key={proj.id || proj.path} value={proj.path}>
                {proj.name || proj.path}
              </option>
            ))}
          </select>

          <div
            className="chip-row feat-status-chips"
            role="group"
            aria-label="Lọc theo trạng thái Feature"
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
              <p className="empty-state-title">Đang tải Feature...</p>
            </div>
          ) : loadError ? (
            <div className="empty-state">
              <p className="empty-state-title">Không thể tải Feature.</p>
              <p className="empty-state-desc">{loadError}</p>
              <div className="feat-controls-row" style={{ justifyContent: "center" }}>
                <button
                  type="button"
                  className="btn btn--primary btn--sm feat-touch-btn"
                  disabled={loading || busy}
                  onClick={() => void onRefresh()}
                >
                  Thử lại
                </button>
                <button
                  type="button"
                  className="btn btn--sm feat-touch-btn"
                  onClick={() => onSelectFeature(null)}
                >
                  ← Danh sách Feature
                </button>
              </div>
            </div>
          ) : (
            <div className="empty-state">
              <p className="empty-state-title">Không tìm thấy Feature này.</p>
              <p className="empty-state-desc">
                Feature này có thể đã bị xóa hoặc liên kết thông báo không còn
                hợp lệ.
              </p>
              <button
                type="button"
                className="btn btn--sm feat-touch-btn"
                onClick={() => onSelectFeature(null)}
              >
                ← Quay lại danh sách Features
              </button>
            </div>
          )
        ) : (
          <div className="feat-list-stack">
            {banners.length > 0 && (
              <section
                className="feat-banners"
                aria-label="Các Feature đang hoạt động"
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
                          Xác nhận
                        </button>
                      )}
                      {banner.latestSessionId && (
                        <button
                          type="button"
                          className="btn btn--sm feat-touch-btn"
                          onClick={() => onOpenSession(banner.latestSessionId!)}
                        >
                          Mở Chat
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
                              "Không thể tạm dừng Feature."
                            )
                          }
                        >
                          Tạm dừng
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
                              "Không thể tiếp tục Feature."
                            )
                          }
                        >
                          Tiếp tục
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
                    ? "Chưa có Feature nào"
                    : "Không có Feature phù hợp bộ lọc"}
                </p>
                <p className="empty-state-desc">
                  {features.length === 0
                    ? "Tạo Feature để AI tự phân tích yêu cầu thành danh sách task và chạy tự động."
                    : "Thử đổi dự án hoặc bộ lọc trạng thái khác."}
                </p>
                <button
                  type="button"
                  className="btn btn--primary btn--sm feat-touch-btn"
                  onClick={() => setCreateSheetOpen(true)}
                >
                  + Tạo Feature đầu tiên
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
                        Hiện tại: {feature.progress.currentTaskTitle}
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
        onClose={() => setCreateSheetOpen(false)}
        onCreated={(created) => {
          onFeatureUpserted?.(created);
          onSelectFeature(created.id);
          void onRefresh();
        }}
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
                ? "Xác nhận hủy lượt chạy Feature"
                : confirmModal.kind === "delete_feature"
                  ? "Xác nhận xóa Feature"
                  : "Xác nhận xóa Task"
            }
          >
            <div className="sheet-handle" />
            <div className="sheet-header">
              <h3 className="sheet-title">
                {confirmModal.kind === "cancel_run"
                  ? "Hủy lượt chạy Feature?"
                  : confirmModal.kind === "delete_feature"
                    ? "Xóa Feature?"
                    : "Xóa Task?"}
              </h3>
              <button
                type="button"
                className="icon-btn"
                aria-label="Đóng"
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
                    Lượt chạy hiện tại của{" "}
                    <strong>"{confirmModal.feature.title}"</strong> sẽ bị dừng.
                  </p>
                  <div className="setting-card">
                    <div className="option-main">
                      <span className="option-name">
                        Dừng phiên agent đang chạy
                      </span>
                      <span className="option-desc">
                        Gửi lệnh dừng tới phiên hiện tại nếu agent vẫn đang xử
                        lý.
                      </span>
                    </div>
                    <button
                      type="button"
                      role="switch"
                      aria-checked={confirmModal.stopActiveSession}
                      aria-label="Dừng phiên agent đang chạy"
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
                  Xác nhận xóa Feature{" "}
                  <strong>"{confirmModal.feature.title}"</strong>? Các phiên
                  chat liên kết vẫn được giữ lại.
                </p>
              ) : (
                <p className="feat-muted-hint">
                  Xác nhận xóa task <strong>"{confirmModal.task.title}"</strong>{" "}
                  khỏi Feature này?
                </p>
              )}

              <div className="action-btn-row">
                <button
                  type="button"
                  className="btn"
                  disabled={busy}
                  onClick={() => setConfirmModal(null)}
                >
                  Quay lại
                </button>
                <button
                  type="button"
                  className="btn btn--danger"
                  disabled={busy}
                  onClick={() => void handleConfirmModalSubmit()}
                >
                  {busy
                    ? "Đang xử lý..."
                    : confirmModal.kind === "cancel_run"
                      ? "Xác nhận hủy"
                      : "Xác nhận xóa"}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}
    </>
  );
}
