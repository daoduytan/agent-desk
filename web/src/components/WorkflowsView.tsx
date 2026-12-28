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
      setSyncedEditError("Please select or enter a workspace path.");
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
            ? "Steps saved, but failed to update execution project."
            : "Failed to update workflow steps."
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
      setActionError(formatApiError(err, "Action failed."));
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
            ← All Runs
          </button>
          <button
            type="button"
            className="btn btn--sm"
            disabled={loading || controlsBusy}
            onClick={() => void onRefresh()}
          >
            ↻ Refresh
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
              <span className="wf-pill wf-pill--completed">Auto-Approve: On</span>
            )}
          </div>

          {run.workspacePath && (
            <div className="wf-workspace-path mono">{run.workspacePath}</div>
          )}

          {run.waitingCurrentTurn && (
            <div className="banner banner--info" style={{ margin: 0 }}>
              <span>
                Waiting for the attached session&apos;s current turn to finish
                before starting Step 1.
              </span>
            </div>
          )}

          {run.pauseReason && (
            <div className="banner banner--warn" style={{ margin: 0 }}>
              <span>Pause reason: {run.pauseReason}</span>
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
                Open Session →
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
                    "Failed to update Auto-Approve."
                  )
                }
              >
                {run.autoApprove ? "Auto-Approve: On" : "Auto-Approve: Off"}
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
                    "Failed to pause workflow."
                  )
                }
              >
                ⏸ Pause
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
                    "Failed to resume workflow."
                  )
                }
              >
                ▶ Resume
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
                      "Failed to retry step."
                    )
                  }
                >
                  ↺ Retry (Reuse session)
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
                      "Failed to retry step with new session."
                    )
                  }
                >
                  ↺ Retry (New session)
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
                    "Failed to skip step."
                  )
                }
              >
                ⏭ Skip step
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
                Edit steps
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
                ■ Cancel Workflow
              </button>
            ) : (
              <button
                type="button"
                className="btn btn--danger btn--sm"
                disabled={controlsBusy}
                onClick={() => setConfirmModal({ kind: "delete_run", run })}
              >
                Delete Run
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
            aria-label="Edit steps and project"
          >
            <div className="wf-run-editor-head">
              <h3 className="wf-run-editor-title">
                Edit steps &amp; Project
              </h3>
              <button
                type="button"
                className="icon-btn"
                aria-label="Close editor"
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
                aria-label="Execution project path"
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
                Cancel
              </button>
              <button
                type="button"
                className="btn btn--primary"
                disabled={controlsBusy}
                onClick={() => void handleSaveRunEdit(run)}
              >
                {editSaving ? "Saving..." : "Save Changes"}
              </button>
            </div>
          </section>
        )}

        <div className="wf-timeline-section">
          <div className="inbox-section-header">
            <span>Steps</span>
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
                      <span className="wf-meta-badge">Attempt {step.attempts}</span>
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
                        Open Session →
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
                              aria-label={`Preview ${attName}`}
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
                    <div className="wf-step-note">Note: {step.note}</div>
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
                            ? "Hide sent prompt ▾"
                            : "View sent prompt ▸"}
                        </button>
                      )}
                      {hasOutput && (
                        <button
                          type="button"
                          className="btn btn--sm"
                          onClick={() => toggleKey(setExpandedOutput, stepKey)}
                        >
                          {showOutput ? "Hide output ▾" : "View output ▸"}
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
            aria-label={isViewingRunDetail ? "Back to Runs" : "Back to sessions"}
            onClick={handleBackButton}
          >
            ←
          </button>

          <div className="detail-title-group">
            <span className="detail-title">Workflows</span>
            <span className="detail-subtitle">
              <span>{activeRunsCount} running</span>
              {checkpointCount > 0 && (
                <>
                  <span>·</span>
                  <span>{checkpointCount} awaiting approval</span>
                </>
              )}
              <span>·</span>
              <span>{templates.length} templates</span>
            </span>
          </div>

          <div className="header-actions">
            <button
              type="button"
              className="btn btn--sm"
              onClick={onOpenCreateTemplate}
            >
              + Template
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
              ▶ Run
            </button>
          </div>
        </div>

        <div className="wf-header-tabs">
          <div className="segmented" role="tablist" aria-label="Workflows tabs">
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
              Schedules ({countEnabledAutomations(automationJobs)}/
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
            aria-label="Dismiss error"
            onClick={() => setActionError(null)}
          >
            ×
          </button>
        </div>
      )}

      {tab === "runs" && selectedRunId === null && (
        <div className="inbox-controls">
          <div className="wf-runs-filter-row">
            <div className="chip-row" role="group" aria-label="Filter workflow runs">
              <button
                type="button"
                className={`chip ${runFilter === "active" ? "chip--active" : ""}`}
                onClick={() => setRunFilter("active")}
              >
                Running <span className="chip-count">{activeRunsCount}</span>
              </button>
              <button
                type="button"
                className={`chip ${runFilter === "all" ? "chip--active" : ""}`}
                onClick={() => setRunFilter("all")}
              >
                All <span className="chip-count">{runs.length}</span>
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
                <p className="empty-state-title">Loading workflow run...</p>
              </div>
            ) : (
              <div className="empty-state">
                <p className="empty-state-title">Workflow Run Not Found</p>
                <p className="empty-state-desc">
                  This run may have been deleted or exceeded the recent history
                  limit.
                </p>
                <button
                  type="button"
                  className="btn btn--sm"
                  onClick={() => onSelectRun(null)}
                >
                  ← Back to Runs
                </button>
              </div>
            )
          ) : filteredRuns.length === 0 ? (
            <div className="empty-state">
              <p className="empty-state-title">
                {runFilter === "active"
                  ? "No active workflows"
                  : "No workflow runs yet"}
              </p>
              <p className="empty-state-desc">
                {runFilter === "active" && runs.length > 0
                  ? `${runs.length} run(s) in history.`
                  : "Tap \"▶ Run\" to start a new workflow or pick a Template."}
              </p>
              <div className="action-btn-row" style={{ justifyContent: "center" }}>
                {runFilter === "active" && runs.length > 0 && (
                  <button
                    type="button"
                    className="btn btn--sm"
                    onClick={() => setRunFilter("all")}
                  >
                    View all ({runs.length})
                  </button>
                )}
                <button
                  type="button"
                  className="btn btn--primary btn--sm"
                  onClick={() => onOpenStartRun()}
                >
                  ▶ Run Workflow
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
                    <span className="wf-pill wf-pill--completed">Auto-Approve</span>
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
            <p className="empty-state-title">No workflow templates yet</p>
            <p className="empty-state-desc">
              Create multi-step templates to reuse Antigravity workflows with
              Checkpoint approvals.
            </p>
            <button
              type="button"
              className="btn btn--primary btn--sm"
              onClick={onOpenCreateTemplate}
            >
              + New Template
            </button>
          </div>
        ) : (
          templates.map((tpl) => (
            <article key={tpl.id} className="wf-card">
              <div className="wf-card-head">
                <h3 className="wf-card-title">{tpl.name}</h3>
                <span className="wf-meta-badge">
                  {tpl.steps.length} {tpl.steps.length === 1 ? "step" : "steps"}
                </span>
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
                    Default Auto-Approve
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
                  ▶ Run Now
                </button>
                {onScheduleTemplate && (
                  <button
                    type="button"
                    className="btn btn--sm"
                    disabled={actionBusy}
                    onClick={() => onScheduleTemplate(tpl)}
                  >
                    Schedule
                  </button>
                )}
                <button
                  type="button"
                  className="btn btn--sm"
                  disabled={actionBusy}
                  onClick={() => onOpenEditTemplate(tpl)}
                >
                  Edit
                </button>
                <button
                  type="button"
                  className="btn btn--danger btn--sm"
                  disabled={actionBusy}
                  onClick={() =>
                    setConfirmModal({ kind: "delete_template", template: tpl })
                  }
                >
                  Delete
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
                ? "Confirm cancel workflow"
                : confirmModal.kind === "delete_run"
                  ? "Confirm delete workflow run"
                  : "Confirm delete workflow template"
            }
          >
            <div className="sheet-handle" />
            <div className="sheet-header">
              <h3 className="sheet-title">
                {confirmModal.kind === "cancel_run"
                  ? "Cancel Workflow?"
                  : confirmModal.kind === "delete_run"
                    ? "Delete Workflow Run?"
                    : "Delete Workflow Template?"}
              </h3>
              <button
                type="button"
                className="icon-btn"
                aria-label="Close"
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
                    will stop immediately and remaining steps will be marked as
                    skipped.
                  </p>

                  {confirmModal.run.currentSessionId?.trim() && (
                    <div className="setting-card">
                      <div className="option-main">
                        <span className="option-name">
                          Stop active session
                        </span>
                        <span className="option-desc">
                          Send a stop command to the workflow&apos;s current
                          session if the agent is still running.
                        </span>
                      </div>
                      <button
                        type="button"
                        role="switch"
                        aria-checked={confirmModal.stopActiveSession}
                        aria-label="Stop active session"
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
                  Delete workflow run{" "}
                  <strong>
                    "{confirmModal.run.name || confirmModal.run.id}"
                  </strong>{" "}
                  from history?
                </p>
              ) : (
                <p className="setting-hint" style={{ margin: 0 }}>
                  Delete template{" "}
                  <strong>"{confirmModal.template.name}"</strong>? Previous
                  workflow runs will be kept.
                </p>
              )}

              <div className="action-btn-row">
                <button
                  type="button"
                  className="btn"
                  disabled={actionBusy}
                  onClick={() => setConfirmModal(null)}
                >
                  Back
                </button>
                <button
                  type="button"
                  className="btn btn--danger"
                  disabled={actionBusy}
                  onClick={() => void handleConfirmModalSubmit()}
                >
                  {actionBusy
                    ? "Processing..."
                    : confirmModal.kind === "cancel_run"
                      ? "Cancel Workflow"
                      : "Delete"}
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
