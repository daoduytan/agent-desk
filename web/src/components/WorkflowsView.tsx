import { useEffect, useMemo, useRef, useState } from "react";
import {
  buildAttachmentContentUrl,
  cancelWorkflowRun,
  deleteWorkflowRun,
  deleteWorkflowTemplate,
  formatApiError,
  pauseWorkflowRun,
  resumeWorkflowRun,
  setWorkflowRunAutoApprove,
  updateWorkflowRunProject,
  updateWorkflowRunSteps,
} from "../api";
import {
  canEditWorkflowRunSteps,
  cleanStepSpecForSubmit,
  collectWorkflowProjectOptions,
  collectWorkflowTargetSessions,
  countActiveWorkflowRuns,
  filterWorkflowRuns,
  getEditableStepStartIndex,
  getWorkflowRunDetailActions,
  isActiveWorkflowRun,
  normalizeWorkspaceForCompare,
  reconcileEditingRunTransition,
  saveWorkflowRunEdit,
  toWorkflowStepSpec,
  validateWorkflowSteps,
  workflowRunProgressLabel,
  workflowRunStatusLabel,
  workflowStepDisplayTitle,
  workflowStepKindLabel,
  workflowStepStatusLabel,
  type WorkflowRunFilter,
  type WorkflowTab,
} from "../lib/workflows";
import { countEnabledAutomations } from "../lib/automations";
import {
  normalizePathForCompare,
  type AgentModelInfo,
  type AutomationJob,
  type AutomationRun,
  type Project,
  type ServerStreamingTurn,
  type Session,
  type WorkflowRun,
  type WorkflowStepSpec,
  type WorkflowTemplate,
} from "../types";
import { AutomationSchedulesTab } from "./AutomationSchedulesTab";
import { ImageLightboxModal } from "./ImageLightboxModal";
import { WorkflowCheckpointCard } from "./WorkflowCheckpointCard";
import { WorkflowStepEditor } from "./WorkflowTemplateSheet";

export interface WorkflowsViewProps {
  tab: WorkflowTab;
  selectedRunId: string | null;
  templates: WorkflowTemplate[];
  runs: WorkflowRun[];
  sessions: Session[];
  projects?: Project[];
  availableModels?: AgentModelInfo[];
  defaultModelId?: string | null;
  streamingTurns?: Record<string, ServerStreamingTurn>;
  automationJobs?: AutomationJob[];
  automationRuns?: AutomationRun[];
  keepAwake?: boolean;
  loading: boolean;
  onBackToInbox: () => void;
  onChangeTab: (tab: WorkflowTab) => void;
  onSelectRun: (runId: string | null) => void;
  onOpenSession: (sessionId: string) => void;
  onOpenCreateTemplate: () => void;
  onOpenEditTemplate: (template: WorkflowTemplate) => void;
  onOpenStartRun: (templateId?: string) => void;
  onOpenAutomationJob?: (job: AutomationJob | null) => void;
  onScheduleTemplate?: (template: WorkflowTemplate) => void;
  onEnableKeepAwake?: () => void;
  onRefresh: () => Promise<void>;
}

type ConfirmModalState =
  | { kind: "cancel_run"; run: WorkflowRun; stopActiveSession: boolean }
  | { kind: "delete_run"; run: WorkflowRun }
  | { kind: "delete_template"; template: WorkflowTemplate };

export function WorkflowsView({
  tab,
  selectedRunId,
  templates,
  runs,
  sessions,
  projects = [],
  availableModels = [],
  defaultModelId = null,
  streamingTurns,
  automationJobs = [],
  automationRuns = [],
  keepAwake = false,
  loading,
  onBackToInbox,
  onChangeTab,
  onSelectRun,
  onOpenSession,
  onOpenCreateTemplate,
  onOpenEditTemplate,
  onOpenStartRun,
  onOpenAutomationJob,
  onScheduleTemplate,
  onEnableKeepAwake,
  onRefresh,
}: WorkflowsViewProps) {
  const [runFilter, setRunFilter] = useState<WorkflowRunFilter>("active");
  const [expandedRendered, setExpandedRendered] = useState<
    Record<string, boolean>
  >({});
  const [expandedOutput, setExpandedOutput] = useState<Record<string, boolean>>(
    {}
  );
  const [actionBusy, setActionBusy] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const [confirmModal, setConfirmModal] = useState<ConfirmModalState | null>(
    null
  );
  const [editingRunId, setEditingRunId] = useState<string | null>(null);
  const [editLockedSteps, setEditLockedSteps] = useState<WorkflowStepSpec[]>([]);
  const [editSteps, setEditSteps] = useState<WorkflowStepSpec[]>([]);
  const [editActiveStepIdx, setEditActiveStepIdx] = useState(0);
  const [editWorkspacePath, setEditWorkspacePath] = useState("");
  const [editProjectName, setEditProjectName] = useState("");
  const [editSaving, setEditSaving] = useState(false);
  const [editError, setEditError] = useState<string | null>(null);
  const [lightboxImage, setLightboxImage] = useState<{
    src: string;
    name: string;
  } | null>(null);
  const editErrorRef = useRef<string | null>(null);
  editErrorRef.current = editError;

  const setSyncedEditError = (nextError: string | null) => {
    editErrorRef.current = nextError;
    setEditError(nextError);
  };

  const sessionIdsSet = useMemo(() => {
    const set = new Set<string>();
    for (const s of sessions) {
      if (s.id) set.add(s.id);
    }
    return set;
  }, [sessions]);

  const activeRunsCount = useMemo(() => countActiveWorkflowRuns(runs), [runs]);
  const checkpointCount = useMemo(
    () => runs.filter((r) => r.status === "waiting_checkpoint").length,
    [runs]
  );

  const selectedRun = useMemo(() => {
    if (!selectedRunId) return null;
    return runs.find((r) => r.id === selectedRunId) ?? null;
  }, [runs, selectedRunId]);

  useEffect(() => {
    if (selectedRun && !isActiveWorkflowRun(selectedRun)) {
      setRunFilter("all");
    }
  }, [selectedRun]);

  const filteredRuns = useMemo(
    () => filterWorkflowRuns(runs, runFilter),
    [runs, runFilter]
  );

  const projectOptions = useMemo(
    () => collectWorkflowProjectOptions(projects, sessions),
    [projects, sessions]
  );

  const editTargetSessions = useMemo(() => {
    if (!editingRunId) return [];
    const editingRun = runs.find((r) => r.id === editingRunId);
    if (!editingRun) return [];
    return collectWorkflowTargetSessions(sessions, runs, {
      workspacePath: editWorkspacePath || editingRun.workspacePath,
      streamingTurns,
    });
  }, [editingRunId, runs, sessions, editWorkspacePath, streamingTurns]);

  const closeRunEditor = () => {
    setEditingRunId(null);
    setEditLockedSteps([]);
    setEditSteps([]);
    setEditActiveStepIdx(0);
    setEditWorkspacePath("");
    setEditProjectName("");
    setEditSaving(false);
    setSyncedEditError(null);
  };

  const openRunEditor = (run: WorkflowRun) => {
    if (!canEditWorkflowRunSteps(run) || editSaving || actionBusy) return;
    const start = getEditableStepStartIndex(run);
    setEditingRunId(run.id);
    setEditLockedSteps(run.steps.slice(0, start).map(toWorkflowStepSpec));
    setEditSteps(run.steps.slice(start).map(toWorkflowStepSpec));
    setEditActiveStepIdx(0);
    setEditWorkspacePath(run.workspacePath ?? "");
    setEditProjectName(run.projectName ?? "");
    setEditSaving(false);
    setSyncedEditError(null);
  };

  useEffect(() => {
    if (!editingRunId || editSaving) return;
    if (tab !== "runs" || selectedRunId !== editingRunId) {
      closeRunEditor();
      return;
    }
    const updatedRun = runs.find((r) => r.id === editingRunId);
    const synced = reconcileEditingRunTransition({
      updatedRun,
      prevLockedSteps: editLockedSteps,
      prevEditingSteps: editSteps,
      editError: editErrorRef.current,
    });
    if (synced.closeEditor) {
      if (synced.promotedActionError) {
        setActionError(synced.promotedActionError);
      }
      closeRunEditor();
      return;
    }
    if (synced.lockedChanged) {
      setEditLockedSteps(synced.lockedSteps);
    }
    if (synced.tailChanged) {
      setEditSteps(synced.editingSteps);
      setEditActiveStepIdx((prev) =>
        synced.editingSteps.length === 0
          ? 0
          : Math.min(prev + synced.prependedCount, synced.editingSteps.length - 1)
      );
    }
  }, [
    runs,
    editingRunId,
    editSaving,
    tab,
    selectedRunId,
    editLockedSteps,
    editSteps,
  ]);

  const handleSaveRunEdit = async (run: WorkflowRun) => {
    if (editSaving || actionBusy) return;

    const cleanWs = editWorkspacePath.trim();
    if (!cleanWs) {
      setSyncedEditError("Vui lòng chọn hoặc nhập đường dẫn workspace.");
      return;
    }

    const stepError = validateWorkflowSteps(
      editSteps,
      false,
      editLockedSteps.length > 0
    );
    if (stepError) {
      setSyncedEditError(stepError);
      return;
    }

    const cleanedTailSteps = editSteps.map((step) =>
      cleanStepSpecForSubmit(step, false)
    );
    const workspaceChanged =
      normalizeWorkspaceForCompare(cleanWs) !==
      normalizeWorkspaceForCompare(run.workspacePath ?? "");
    const fallbackProj = cleanWs.split("/").filter(Boolean).pop() ?? "";
    const resolvedProjectName = editProjectName.trim() || fallbackProj;

    setEditSaving(true);
    setSyncedEditError(null);
    let savedStepsRun: WorkflowRun | null = null;
    try {
      await saveWorkflowRunEdit({
        workspaceChanged,
        updateSteps: async () => {
          const updated = await updateWorkflowRunSteps(run.id, cleanedTailSteps);
          savedStepsRun = updated;
          return updated;
        },
        updateProject: async () =>
          updateWorkflowRunProject(run.id, {
            workspacePath: cleanWs,
            projectName: resolvedProjectName,
            ...(run.nodeId?.trim() ? { nodeId: run.nodeId.trim() } : {}),
          }),
      });
      await onRefresh();
      closeRunEditor();
    } catch (err) {
      if (savedStepsRun) {
        const updatedRun: WorkflowRun = savedStepsRun;
        const start = getEditableStepStartIndex(updatedRun);
        const nextLocked = updatedRun.steps.slice(0, start).map(toWorkflowStepSpec);
        const nextTail = updatedRun.steps.slice(start).map(toWorkflowStepSpec);
        setEditLockedSteps(nextLocked);
        setEditSteps(nextTail);
        setEditActiveStepIdx((prev) =>
          nextTail.length === 0 ? 0 : Math.min(prev, nextTail.length - 1)
        );
        try {
          await onRefresh();
        } catch {
          // Keep the step-2 error visible below so the user can retry project update.
        }
      }
      setSyncedEditError(
        formatApiError(
          err,
          savedStepsRun
            ? "Đã lưu các bước nhưng không thể cập nhật dự án thực thi."
            : "Không thể cập nhật các bước của workflow."
        )
      );
    } finally {
      setEditSaving(false);
    }
  };

  const runAction = async (fn: () => Promise<unknown>, fallbackErr: string) => {
    if (actionBusy || editSaving) return;
    setActionBusy(true);
    setActionError(null);
    try {
      await fn();
      await onRefresh();
    } catch (err) {
      setActionError(formatApiError(err, fallbackErr));
    } finally {
      setActionBusy(false);
    }
  };

  const handleConfirmModalSubmit = async () => {
    if (!confirmModal || actionBusy || editSaving) return;
    setActionBusy(true);
    setActionError(null);
    try {
      if (confirmModal.kind === "cancel_run") {
        await cancelWorkflowRun(confirmModal.run.id, {
          stopActiveSession: confirmModal.stopActiveSession,
        });
      } else if (confirmModal.kind === "delete_run") {
        await deleteWorkflowRun(confirmModal.run.id);
        if (selectedRunId === confirmModal.run.id) {
          onSelectRun(null);
        }
      } else if (confirmModal.kind === "delete_template") {
        await deleteWorkflowTemplate(confirmModal.template.id);
      }
      setConfirmModal(null);
      await onRefresh();
    } catch (err) {
      setActionError(formatApiError(err, "Thao tác thất bại."));
      setConfirmModal(null);
    } finally {
      setActionBusy(false);
    }
  };

  const toggleKey = (
    setter: React.Dispatch<React.SetStateAction<Record<string, boolean>>>,
    key: string
  ) => {
    setter((prev) => ({ ...prev, [key]: !prev[key] }));
  };

  const isViewingRunDetail = tab === "runs" && selectedRunId !== null;

  const handleBackButton = () => {
    if (isViewingRunDetail) {
      onSelectRun(null);
    } else {
      onBackToInbox();
    }
  };

  const renderRunDetail = (run: WorkflowRun) => {
    const active = isActiveWorkflowRun(run);
    const canEdit = canEditWorkflowRunSteps(run);
    const isEditingRun = editingRunId === run.id;
    const controlsBusy = actionBusy || editSaving;
    const detailActions = getWorkflowRunDetailActions(run);
    const targetSessionId = [
      run.currentSessionId?.trim() ?? "",
      run.attachedSessionId?.trim() ?? "",
      run.parentSessionId?.trim() ?? "",
    ].find((sid) => sid.length > 0 && sessionIdsSet.has(sid));

    return (
      <div className="wf-detail-stack">
        <div className="wf-detail-back-row">
          <button
            type="button"
            className="btn btn--sm"
            onClick={() => onSelectRun(null)}
          >
            ← Tất cả Runs
          </button>
          <button
            type="button"
            className="btn btn--sm"
            disabled={loading || controlsBusy}
            onClick={() => void onRefresh()}
          >
            ↻ Làm mới
          </button>
        </div>

        <section className="wf-card wf-detail-header-card">
          <div className="wf-card-head">
            <h2 className="wf-card-title">{run.name || run.id}</h2>
            <span className={`wf-pill wf-pill--${run.status}`}>
              {workflowRunStatusLabel(run.status)}
            </span>
          </div>

          <div className="wf-meta-row">
            {run.projectName && (
              <span className="project-tag">{run.projectName}</span>
            )}
            {run.templateName && (
              <span className="wf-meta-badge">Template: {run.templateName}</span>
            )}
            <span className="wf-meta-text">{workflowRunProgressLabel(run)}</span>
            {run.autoApprove && (
              <span className="wf-pill wf-pill--completed">Tự duyệt: Bật</span>
            )}
          </div>

          {run.workspacePath && (
            <div className="wf-workspace-path mono">{run.workspacePath}</div>
          )}

          {run.waitingCurrentTurn && (
            <div className="banner banner--info" style={{ margin: 0 }}>
              <span>
                Đang chờ lượt hiện tại của phiên gắn kèm kết thúc trước khi chạy
                Bước 1.
              </span>
            </div>
          )}

          {run.pauseReason && (
            <div className="banner banner--warn" style={{ margin: 0 }}>
              <span>Lý do tạm dừng: {run.pauseReason}</span>
            </div>
          )}

          {run.errorMessage && (
            <div className="banner banner--error" style={{ margin: 0 }}>
              <span>{run.errorMessage}</span>
            </div>
          )}

          <div className="wf-controls-row">
            {targetSessionId && (
              <button
                type="button"
                className="btn btn--subagent btn--sm"
                onClick={() => onOpenSession(targetSessionId)}
              >
                Mở phiên →
              </button>
            )}

            {active && (
              <button
                type="button"
                className={`btn btn--sm ${
                  run.autoApprove ? "btn--allow" : ""
                }`}
                disabled={controlsBusy}
                onClick={() =>
                  void runAction(
                    () => setWorkflowRunAutoApprove(run.id, !run.autoApprove),
                    "Không thể cập nhật Tự duyệt."
                  )
                }
              >
                {run.autoApprove ? "Tự duyệt: Bật" : "Tự duyệt: Tắt"}
              </button>
            )}

            {run.status === "running" && (
              <button
                type="button"
                className="btn btn--sm wf-btn-warn"
                disabled={controlsBusy}
                onClick={() =>
                  void runAction(
                    () => pauseWorkflowRun(run.id),
                    "Không thể tạm dừng Workflow."
                  )
                }
              >
                ⏸ Tạm dừng
              </button>
            )}

            {detailActions?.canDirectResume && (
              <button
                type="button"
                className="btn btn--primary btn--sm"
                disabled={controlsBusy}
                onClick={() =>
                  void runAction(
                    () =>
                      resumeWorkflowRun(run.id, {
                        action: "retry",
                        retrySessionMode: "reuse",
                      }),
                    "Không thể tiếp tục Workflow."
                  )
                }
              >
                ▶ Tiếp tục
              </button>
            )}

            {detailActions?.canRetryModes && (
              <>
                <button
                  type="button"
                  className="btn btn--primary btn--sm"
                  disabled={controlsBusy}
                  onClick={() =>
                    void runAction(
                      () =>
                        resumeWorkflowRun(run.id, {
                          action: "retry",
                          retrySessionMode: "reuse",
                        }),
                      "Không thể thử lại bước."
                    )
                  }
                >
                  ↺ Thử lại (Dùng lại phiên)
                </button>
                <button
                  type="button"
                  className="btn btn--sm"
                  disabled={controlsBusy}
                  onClick={() =>
                    void runAction(
                      () =>
                        resumeWorkflowRun(run.id, {
                          action: "retry",
                          retrySessionMode: "new",
                        }),
                      "Không thể thử lại bước với phiên mới."
                    )
                  }
                >
                  ↺ Thử lại (Phiên mới)
                </button>
              </>
            )}

            {detailActions?.canSkip && (
              <button
                type="button"
                className="btn btn--sm"
                disabled={controlsBusy}
                onClick={() =>
                  void runAction(
                    () => resumeWorkflowRun(run.id, { action: "skip" }),
                    "Không thể bỏ qua bước."
                  )
                }
              >
                ⏭ Bỏ qua bước
              </button>
            )}

            {canEdit && (
              <button
                type="button"
                className={`btn btn--sm ${isEditingRun ? "btn--primary" : ""}`}
                disabled={controlsBusy}
                aria-expanded={isEditingRun}
                onClick={() =>
                  isEditingRun ? closeRunEditor() : openRunEditor(run)
                }
              >
                Sửa bước
              </button>
            )}

            {active ? (
              <button
                type="button"
                className="btn btn--danger btn--sm"
                disabled={controlsBusy}
                onClick={() =>
                  setConfirmModal({
                    kind: "cancel_run",
                    run,
                    stopActiveSession: false,
                  })
                }
              >
                ■ Hủy Workflow
              </button>
            ) : (
              <button
                type="button"
                className="btn btn--danger btn--sm"
                disabled={controlsBusy}
                onClick={() => setConfirmModal({ kind: "delete_run", run })}
              >
                Xóa Run
              </button>
            )}
          </div>
        </section>

        {run.status === "waiting_checkpoint" && (
          <WorkflowCheckpointCard
            run={run}
            onOpenSession={onOpenSession}
            onAfterDecision={onRefresh}
          />
        )}

        {isEditingRun && canEdit && (
          <section
            className="wf-run-editor"
            aria-label="Chỉnh sửa bước và dự án"
          >
            <div className="wf-run-editor-head">
              <h3 className="wf-run-editor-title">
                Chỉnh sửa bước &amp; Dự án
              </h3>
              <button
                type="button"
                className="icon-btn"
                aria-label="Đóng trình sửa"
                disabled={controlsBusy}
                onClick={closeRunEditor}
              >
                ×
              </button>
            </div>

            {editError && (
              <div
                className="banner banner--error"
                style={{ margin: 0 }}
                role="alert"
              >
                <span>{editError}</span>
              </div>
            )}

            <div className="wf-run-editor-project field-group">
              <span className="field-label">Execution project</span>
              {projectOptions.length > 0 && (
                <div className="chip-row">
                  {projectOptions.map((opt) => {
                    const picked =
                      normalizePathForCompare(editWorkspacePath) ===
                      normalizePathForCompare(opt.workspacePath);
                    return (
                      <button
                        key={opt.workspacePath}
                        type="button"
                        className={`chip ${picked ? "chip--active" : ""}`}
                        disabled={controlsBusy}
                        onClick={() => {
                          setEditWorkspacePath(opt.workspacePath);
                          setEditProjectName(opt.projectName);
                          setSyncedEditError(null);
                        }}
                      >
                        {opt.projectName}
                      </button>
                    );
                  })}
                </div>
              )}
              <input
                type="text"
                className="text-input mono"
                placeholder="/Users/.../my-project"
                aria-label="Đường dẫn Execution project"
                value={editWorkspacePath}
                disabled={controlsBusy}
                onChange={(e) => {
                  setEditWorkspacePath(e.target.value);
                  setEditProjectName("");
                  setSyncedEditError(null);
                }}
              />
            </div>

            <WorkflowStepEditor
              steps={editSteps}
              lockedSteps={editLockedSteps}
              activeStepIndex={editActiveStepIdx}
              onSelectStep={setEditActiveStepIdx}
              onChangeSteps={(next, nextIdx) => {
                setEditSteps(next);
                if (nextIdx !== undefined) setEditActiveStepIdx(nextIdx);
                setSyncedEditError(null);
              }}
              availableModels={availableModels}
              defaultModelId={defaultModelId}
              disabled={controlsBusy}
              idPrefix={`wf-run-edit-${run.id}`}
              allowExistingSession={true}
              targetSessions={editTargetSessions}
              attachmentMode="full"
              workspacePath={editWorkspacePath.trim() || run.workspacePath}
            />

            <div className="wf-run-editor-actions action-btn-row">
              <button
                type="button"
                className="btn"
                disabled={controlsBusy}
                onClick={closeRunEditor}
              >
                Huỷ
              </button>
              <button
                type="button"
                className="btn btn--primary"
                disabled={controlsBusy}
                onClick={() => void handleSaveRunEdit(run)}
              >
                {editSaving ? "Đang lưu..." : "Lưu thay đổi"}
              </button>
            </div>
          </section>
        )}

        <div className="wf-timeline-section">
          <div className="inbox-section-header">
            <span>Các bước</span>
            <span className="inbox-section-count">{run.steps.length}</span>
          </div>

          <div className="wf-timeline-list">
            {run.steps.map((step, idx) => {
              const isCurrent =
                active && !run.waitingCurrentTurn && idx === run.currentStepIndex;
              const stepKey = `${run.id}:${step.id || idx}`;
              const showRendered = Boolean(expandedRendered[stepKey]);
              const showOutput = Boolean(expandedOutput[stepKey]);
              const stepSid = step.sessionId?.trim() ?? "";
              const hasRendered = Boolean(step.renderedPrompt?.trim());
              const hasOutput = Boolean(step.outputSummary?.trim());

              return (
                <article
                  key={stepKey}
                  className={`wf-step-card ${
                    isCurrent ? "wf-step-card--current" : ""
                  }`}
                >
                  <div className="wf-card-head">
                    <h4 className="wf-step-card-title">
                      {workflowStepDisplayTitle(step, idx)}
                    </h4>
                    <span className={`wf-pill wf-pill--step-${step.status}`}>
                      {workflowStepStatusLabel(step.status)}
                    </span>
                  </div>

                  <div className="wf-meta-row">
                    <span className="wf-meta-badge">
                      {workflowStepKindLabel(step)}
                    </span>
                    {step.attempts > 1 && (
                      <span className="wf-meta-badge">Lần {step.attempts}</span>
                    )}
                    {step.model && (
                      <span className="wf-meta-badge mono">{step.model}</span>
                    )}
                    {stepSid && sessionIdsSet.has(stepSid) && (
                      <button
                        type="button"
                        className="inline-link-btn"
                        onClick={() => onOpenSession(stepSid)}
                      >
                        Mở phiên →
                      </button>
                    )}
                  </div>

                  {(step.attachments?.length ?? 0) > 0 && (
                    <div
                      className="wf-step-attachments"
                      data-testid="wf-step-attachments"
                    >
                      {step.attachments!.map((att, attIdx) => {
                        const attName =
                          att.name || att.relPath || "attachment";
                        const attSrc = att.isImage
                          ? buildAttachmentContentUrl(att, {
                              workspacePath: run.workspacePath,
                            })
                          : null;
                        const attKey = `${stepKey}-att-${attIdx}`;
                        if (attSrc) {
                          return (
                            <button
                              key={attKey}
                              type="button"
                              className="wf-step-att-thumb"
                              title={attName}
                              aria-label={`Xem trước ${attName}`}
                              onClick={() =>
                                setLightboxImage({ src: attSrc, name: attName })
                              }
                            >
                              <img src={attSrc} alt={attName} />
                            </button>
                          );
                        }
                        return (
                          <span
                            key={attKey}
                            className="wf-step-att-chip"
                            title={att.relPath || attName}
                          >
                            {att.kind === "workspace" ? "@" : "📄"}{" "}
                            {att.relPath || attName}
                          </span>
                        );
                      })}
                    </div>
                  )}

                  {step.note && (
                    <div className="wf-step-note">Ghi chú: {step.note}</div>
                  )}

                  {step.errorMessage && (
                    <div className="banner banner--error" style={{ margin: 0 }}>
                      <span>{step.errorMessage}</span>
                    </div>
                  )}

                  {(hasRendered || hasOutput) && (
                    <div className="wf-step-toggles">
                      {hasRendered && (
                        <button
                          type="button"
                          className="btn btn--sm"
                          onClick={() => toggleKey(setExpandedRendered, stepKey)}
                        >
                          {showRendered
                            ? "Ẩn prompt đã gửi ▾"
                            : "Xem prompt đã gửi ▸"}
                        </button>
                      )}
                      {hasOutput && (
                        <button
                          type="button"
                          className="btn btn--sm"
                          onClick={() => toggleKey(setExpandedOutput, stepKey)}
                        >
                          {showOutput ? "Ẩn kết quả ▾" : "Xem kết quả ▸"}
                        </button>
                      )}
                    </div>
                  )}

                  {showRendered && hasRendered && (
                    <pre className="wf-code-box">{step.renderedPrompt}</pre>
                  )}

                  {showOutput && hasOutput && (
                    <pre className="wf-code-box wf-code-box--output">
                      {step.outputSummary}
                    </pre>
                  )}
                </article>
              );
            })}
          </div>
        </div>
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
            aria-label={isViewingRunDetail ? "Quay lại Runs" : "Quay lại danh sách phiên"}
            onClick={handleBackButton}
          >
            ←
          </button>

          <div className="detail-title-group">
            <span className="detail-title">Workflows</span>
            <span className="detail-subtitle">
              <span>{activeRunsCount} đang chạy</span>
              {checkpointCount > 0 && (
                <>
                  <span>·</span>
                  <span>{checkpointCount} chờ duyệt</span>
                </>
              )}
              <span>·</span>
              <span>{templates.length} mẫu</span>
            </span>
          </div>

          <div className="header-actions">
            <button
              type="button"
              className="btn btn--sm"
              onClick={onOpenCreateTemplate}
            >
              + Mẫu
            </button>
            <button
              type="button"
              className="btn btn--primary btn--sm"
              onClick={() =>
                onOpenStartRun(
                  tab === "templates" ? templates[0]?.id : undefined
                )
              }
            >
              ▶ Chạy
            </button>
          </div>
        </div>

        <div className="wf-header-tabs">
          <div className="segmented" role="tablist" aria-label="Tab Workflows">
            <button
              type="button"
              role="tab"
              aria-selected={tab === "runs"}
              className={`segmented-btn ${
                tab === "runs" ? "segmented-btn--active" : ""
              }`}
              onClick={() => onChangeTab("runs")}
            >
              Runs ({runs.length})
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={tab === "templates"}
              className={`segmented-btn ${
                tab === "templates" ? "segmented-btn--active" : ""
              }`}
              onClick={() => onChangeTab("templates")}
            >
              Templates ({templates.length})
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={tab === "schedules"}
              className={`segmented-btn ${
                tab === "schedules" ? "segmented-btn--active" : ""
              }`}
              onClick={() => onChangeTab("schedules")}
            >
              Lịch ({countEnabledAutomations(automationJobs)}/
              {automationJobs.length})
            </button>
          </div>
        </div>
      </header>

      {actionError && (
        <div className="banner banner--error" role="alert">
          <span>{actionError}</span>
          <button
            type="button"
            className="banner-dismiss"
            aria-label="Đóng thông báo lỗi"
            onClick={() => setActionError(null)}
          >
            ×
          </button>
        </div>
      )}

      {tab === "runs" && selectedRunId === null && (
        <div className="inbox-controls">
          <div className="wf-runs-filter-row">
            <div className="chip-row" role="group" aria-label="Lọc workflow runs">
              <button
                type="button"
                className={`chip ${runFilter === "active" ? "chip--active" : ""}`}
                onClick={() => setRunFilter("active")}
              >
                Đang chạy <span className="chip-count">{activeRunsCount}</span>
              </button>
              <button
                type="button"
                className={`chip ${runFilter === "all" ? "chip--active" : ""}`}
                onClick={() => setRunFilter("all")}
              >
                Tất cả <span className="chip-count">{runs.length}</span>
              </button>
            </div>
            <button
              type="button"
              className="btn btn--sm"
              disabled={loading}
              onClick={() => void onRefresh()}
            >
              ↻
            </button>
          </div>
        </div>
      )}

      <main className="scroll-area">
        {tab === "schedules" ? (
          <AutomationSchedulesTab
            jobs={automationJobs}
            runs={automationRuns}
            keepAwake={keepAwake}
            onEnableKeepAwake={() => onEnableKeepAwake?.()}
            onRefresh={onRefresh}
            onOpenSession={onOpenSession}
            onOpenWorkflowRun={(runId) => onSelectRun(runId)}
            onCreateJob={() => onOpenAutomationJob?.(null)}
            onEditJob={(job) => onOpenAutomationJob?.(job)}
          />
        ) : tab === "runs" ? (
          selectedRunId !== null ? (
            selectedRun ? (
              renderRunDetail(selectedRun)
            ) : loading && runs.length === 0 ? (
              <div className="empty-state">
                <p className="empty-state-title">Đang tải workflow run...</p>
              </div>
            ) : (
              <div className="empty-state">
                <p className="empty-state-title">Không tìm thấy Workflow Run</p>
                <p className="empty-state-desc">
                  Run này có thể đã bị xóa hoặc vượt quá giới hạn lịch sử gần
                  đây.
                </p>
                <button
                  type="button"
                  className="btn btn--sm"
                  onClick={() => onSelectRun(null)}
                >
                  ← Quay lại danh sách Runs
                </button>
              </div>
            )
          ) : filteredRuns.length === 0 ? (
            <div className="empty-state">
              <p className="empty-state-title">
                {runFilter === "active"
                  ? "Không có workflow nào đang chạy"
                  : "Chưa có workflow run nào"}
              </p>
              <p className="empty-state-desc">
                {runFilter === "active" && runs.length > 0
                  ? `Hiện có ${runs.length} run trong lịch sử.`
                  : "Bấm \"▶ Chạy\" để khởi chạy một workflow mới hoặc chọn từ Template."}
              </p>
              <div className="action-btn-row" style={{ justifyContent: "center" }}>
                {runFilter === "active" && runs.length > 0 && (
                  <button
                    type="button"
                    className="btn btn--sm"
                    onClick={() => setRunFilter("all")}
                  >
                    Xem tất cả ({runs.length})
                  </button>
                )}
                <button
                  type="button"
                  className="btn btn--primary btn--sm"
                  onClick={() => onOpenStartRun()}
                >
                  ▶ Chạy Workflow
                </button>
              </div>
            </div>
          ) : (
            filteredRuns.map((run) => (
              <button
                key={run.id}
                type="button"
                className={`wf-card wf-list-card ${
                  run.status === "waiting_checkpoint"
                    ? "wf-list-card--checkpoint"
                    : ""
                }`}
                onClick={() => onSelectRun(run.id)}
              >
                <div className="wf-card-head">
                  <span className="wf-card-title">{run.name || run.id}</span>
                  <span className={`wf-pill wf-pill--${run.status}`}>
                    {workflowRunStatusLabel(run.status)}
                  </span>
                </div>

                <div className="wf-meta-row">
                  {run.projectName && (
                    <span className="project-tag">{run.projectName}</span>
                  )}
                  <span className="wf-meta-text">
                    {workflowRunProgressLabel(run)}
                  </span>
                  {run.templateName && (
                    <span className="wf-meta-badge">{run.templateName}</span>
                  )}
                  {run.autoApprove && (
                    <span className="wf-pill wf-pill--completed">Tự duyệt</span>
                  )}
                </div>

                {run.pauseReason && (
                  <div className="wf-card-hint wf-card-hint--warn">
                    {run.pauseReason}
                  </div>
                )}
                {run.errorMessage && (
                  <div className="wf-card-hint wf-card-hint--error">
                    {run.errorMessage}
                  </div>
                )}
              </button>
            ))
          )
        ) : templates.length === 0 ? (
          <div className="empty-state">
            <p className="empty-state-title">Chưa có Workflow Template nào</p>
            <p className="empty-state-desc">
              Tạo template nhiều bước để tái sử dụng quy trình làm việc với
              Antigravity và các điểm Checkpoint duyệt.
            </p>
            <button
              type="button"
              className="btn btn--primary btn--sm"
              onClick={onOpenCreateTemplate}
            >
              + Tạo Template mới
            </button>
          </div>
        ) : (
          templates.map((tpl) => (
            <article key={tpl.id} className="wf-card">
              <div className="wf-card-head">
                <h3 className="wf-card-title">{tpl.name}</h3>
                <span className="wf-meta-badge">{tpl.steps.length} bước</span>
              </div>

              {tpl.description && (
                <p className="wf-template-desc">{tpl.description}</p>
              )}

              <div className="wf-meta-row">
                {tpl.defaultProjectName && (
                  <span className="project-tag">{tpl.defaultProjectName}</span>
                )}
                {tpl.autoApprove && (
                  <span className="wf-pill wf-pill--completed">
                    Tự duyệt mặc định
                  </span>
                )}
              </div>

              {tpl.steps.length > 0 && (
                <div className="wf-template-chain">
                  {tpl.steps
                    .map((st, idx) => workflowStepDisplayTitle(st, idx))
                    .join(" → ")}
                </div>
              )}

              <div className="wf-controls-row">
                <button
                  type="button"
                  className="btn btn--primary btn--sm"
                  disabled={actionBusy}
                  onClick={() => onOpenStartRun(tpl.id)}
                >
                  ▶ Chạy ngay
                </button>
                {onScheduleTemplate && (
                  <button
                    type="button"
                    className="btn btn--sm"
                    disabled={actionBusy}
                    onClick={() => onScheduleTemplate(tpl)}
                  >
                    Lập lịch
                  </button>
                )}
                <button
                  type="button"
                  className="btn btn--sm"
                  disabled={actionBusy}
                  onClick={() => onOpenEditTemplate(tpl)}
                >
                  Sửa
                </button>
                <button
                  type="button"
                  className="btn btn--danger btn--sm"
                  disabled={actionBusy}
                  onClick={() =>
                    setConfirmModal({ kind: "delete_template", template: tpl })
                  }
                >
                  Xóa
                </button>
              </div>
            </article>
          ))
        )}
      </main>

      {confirmModal && (
        <div
          className="sheet-backdrop"
          onClick={(e) => {
            if (e.target === e.currentTarget && !actionBusy) {
              setConfirmModal(null);
            }
          }}
        >
          <div
            className="sheet"
            role="alertdialog"
            aria-label={
              confirmModal.kind === "cancel_run"
                ? "Xác nhận hủy Workflow"
                : confirmModal.kind === "delete_run"
                  ? "Xác nhận xóa Workflow Run"
                  : "Xác nhận xóa Workflow Template"
            }
          >
            <div className="sheet-handle" />
            <div className="sheet-header">
              <h3 className="sheet-title">
                {confirmModal.kind === "cancel_run"
                  ? "Hủy Workflow?"
                  : confirmModal.kind === "delete_run"
                    ? "Xóa Workflow Run?"
                    : "Xóa Workflow Template?"}
              </h3>
              <button
                type="button"
                className="icon-btn"
                aria-label="Đóng"
                disabled={actionBusy}
                onClick={() => setConfirmModal(null)}
              >
                ×
              </button>
            </div>

            <div className="sheet-body">
              {confirmModal.kind === "cancel_run" ? (
                <>
                  <p className="setting-hint" style={{ margin: 0 }}>
                    Workflow{" "}
                    <strong>
                      "{confirmModal.run.name || confirmModal.run.id}"
                    </strong>{" "}
                    sẽ dừng ngay và các bước chưa chạy sẽ được đánh dấu bỏ qua.
                  </p>

                  {confirmModal.run.currentSessionId?.trim() && (
                    <div className="setting-card">
                      <div className="option-main">
                        <span className="option-name">
                          Dừng phiên đang chạy
                        </span>
                        <span className="option-desc">
                          Gửi lệnh dừng tới phiên hiện tại của workflow nếu
                          agent vẫn đang xử lý.
                        </span>
                      </div>
                      <button
                        type="button"
                        role="switch"
                        aria-checked={confirmModal.stopActiveSession}
                        aria-label="Dừng phiên đang chạy"
                        className={`toggle-switch ${
                          confirmModal.stopActiveSession
                            ? "toggle-switch--on"
                            : ""
                        }`}
                        disabled={actionBusy}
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
                  )}
                </>
              ) : confirmModal.kind === "delete_run" ? (
                <p className="setting-hint" style={{ margin: 0 }}>
                  Xác nhận xóa workflow run{" "}
                  <strong>
                    "{confirmModal.run.name || confirmModal.run.id}"
                  </strong>{" "}
                  khỏi danh sách lịch sử?
                </p>
              ) : (
                <p className="setting-hint" style={{ margin: 0 }}>
                  Xác nhận xóa template{" "}
                  <strong>"{confirmModal.template.name}"</strong>? Các workflow
                  run đã chạy trước đó vẫn được giữ lại.
                </p>
              )}

              <div className="action-btn-row">
                <button
                  type="button"
                  className="btn"
                  disabled={actionBusy}
                  onClick={() => setConfirmModal(null)}
                >
                  Quay lại
                </button>
                <button
                  type="button"
                  className="btn btn--danger"
                  disabled={actionBusy}
                  onClick={() => void handleConfirmModalSubmit()}
                >
                  {actionBusy
                    ? "Đang xử lý..."
                    : confirmModal.kind === "cancel_run"
                      ? "Xác nhận hủy Workflow"
                      : "Xác nhận xóa"}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}

      <ImageLightboxModal
        image={lightboxImage}
        onClose={() => setLightboxImage(null)}
      />
    </>
  );
}
