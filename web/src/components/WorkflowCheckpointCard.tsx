import { useEffect, useMemo, useRef, useState } from "react";
import { decideWorkflowCheckpoint, formatApiError } from "../api";
import {
  buildCheckpointDecisionPayload,
  getCheckpointRetryTargets,
  getLatestCheckpointPreviewOutput,
  workflowRunProgressLabel,
  workflowStepDisplayTitle,
} from "../lib/workflows";
import type {
  CheckpointDecisionAction,
  WorkflowRetrySessionMode,
  WorkflowRun,
} from "../types";

export interface WorkflowCheckpointCardProps {
  run: WorkflowRun;
  compact?: boolean;
  onOpenSession?: (sessionId: string) => void;
  onAfterDecision?: () => Promise<void>;
}

export function WorkflowCheckpointCard({
  run,
  compact = false,
  onOpenSession,
  onAfterDecision,
}: WorkflowCheckpointCardProps) {
  const retryTargets = useMemo(() => getCheckpointRetryTargets(run), [run]);
  const defaultTargetIndex =
    retryTargets.length > 0
      ? retryTargets[retryTargets.length - 1].index
      : undefined;

  const prevOutput = useMemo(
    () => getLatestCheckpointPreviewOutput(run),
    [run]
  );

  const currentStep =
    run.currentStepIndex >= 0 && run.currentStepIndex < run.steps.length
      ? run.steps[run.currentStepIndex]
      : undefined;

  const stepTitle = currentStep
    ? workflowStepDisplayTitle(currentStep, run.currentStepIndex)
    : "Checkpoint Approval";

  const nextAgentStep = useMemo(() => {
    for (let i = run.currentStepIndex + 1; i < run.steps.length; i += 1) {
      const step = run.steps[i];
      if (step && step.kind === "agent_prompt") {
        return workflowStepDisplayTitle(step, i);
      }
    }
    return null;
  }, [run.currentStepIndex, run.steps]);

  const [note, setNote] = useState("");
  const [showFullPreview, setShowFullPreview] = useState(false);
  const [showRetry, setShowRetry] = useState(false);
  const [confirmCancel, setConfirmCancel] = useState(false);
  const [targetStepIndex, setTargetStepIndex] = useState<number | undefined>(
    defaultTargetIndex
  );
  const [retrySessionMode, setRetrySessionMode] =
    useState<WorkflowRetrySessionMode>("reuse");
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const submittingRef = useRef(false);

  useEffect(() => {
    setNote("");
    setTargetStepIndex(defaultTargetIndex);
    setRetrySessionMode("reuse");
    setShowRetry(false);
    setConfirmCancel(false);
    setShowFullPreview(false);
    setError(null);
  }, [defaultTargetIndex, run.id, run.currentStepIndex]);

  const effectiveTargetIndex =
    targetStepIndex !== undefined &&
    retryTargets.some((t) => t.index === targetStepIndex)
      ? targetStepIndex
      : defaultTargetIndex;

  const previewLimit = compact ? 220 : 420;
  const previewChars = useMemo(() => Array.from(prevOutput), [prevOutput]);
  const previewTruncated = previewChars.length > previewLimit;
  const shownPreview =
    !previewTruncated || showFullPreview
      ? prevOutput
      : `${previewChars.slice(0, previewLimit).join("")}…`;

  const submitDecision = async (action: CheckpointDecisionAction) => {
    if (submittingRef.current) return;
    submittingRef.current = true;
    setSubmitting(true);
    setError(null);
    try {
      const payload = buildCheckpointDecisionPayload({
        action,
        note,
        targetStepIndex: action === "retry" ? effectiveTargetIndex : undefined,
        retrySessionMode: action === "retry" ? retrySessionMode : undefined,
      });
      await decideWorkflowCheckpoint(run.id, payload);
      setNote("");
      setShowRetry(false);
      setConfirmCancel(false);
      if (onAfterDecision) {
        await onAfterDecision();
      }
    } catch (err) {
      setError(
        formatApiError(err, "Failed to submit checkpoint decision.")
      );
    } finally {
      submittingRef.current = false;
      setSubmitting(false);
    }
  };

  return (
    <section
      className={`wf-checkpoint-card ${
        compact ? "wf-checkpoint-card--compact" : ""
      }`}
      aria-label={`Checkpoint: ${stepTitle}`}
    >
      <div className="wf-checkpoint-meta">
        <span className="wf-pill wf-pill--waiting_checkpoint">
          Waiting for Approval
        </span>
        <span className="wf-checkpoint-progress">
          {workflowRunProgressLabel(run)}
        </span>
      </div>

      <div className="wf-checkpoint-head">
        <h3 className="wf-checkpoint-title">{stepTitle}</h3>
        <span className="wf-checkpoint-sub">
          {run.projectName ? `${run.projectName} · ` : ""}
          {run.name || run.id}
        </span>
      </div>

      {error && (
        <div className="banner banner--error" style={{ margin: 0 }} role="alert">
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

      {prevOutput.length > 0 && (
        <div className="wf-checkpoint-preview">
          <div className="wf-checkpoint-preview-head">
            <span className="field-label">Previous Step Summary</span>
            {previewTruncated && (
              <button
                type="button"
                className="inline-link-btn"
                onClick={() => setShowFullPreview((prev) => !prev)}
              >
                {showFullPreview ? "Show less" : "Show full"}
              </button>
            )}
          </div>
          <p className="wf-checkpoint-preview-text">{shownPreview}</p>
        </div>
      )}

      <div className="field-group">
        <label
          className="field-label"
          htmlFor={`wf-cp-note-${run.id}`}
        >
          Feedback / additional instructions (optional)
        </label>
        <textarea
          id={`wf-cp-note-${run.id}`}
          className="text-area wf-checkpoint-note"
          rows={compact ? 2 : 3}
          placeholder="Enter instructions for the next step or feedback if retrying..."
          value={note}
          disabled={submitting}
          onChange={(e) => setNote(e.target.value)}
        />
        {nextAgentStep && (
          <span className="detail-header-hint">
            When you click Approve & Continue, this note will be passed to {nextAgentStep}.
          </span>
        )}
      </div>

      {showRetry && retryTargets.length > 0 && (
        <div className="wf-checkpoint-retry-panel">
          <div className="field-group">
            <label
              className="field-label"
              htmlFor={`wf-cp-retry-step-${run.id}`}
            >
              Select step to retry
            </label>
            <select
              id={`wf-cp-retry-step-${run.id}`}
              className="select-input"
              value={
                effectiveTargetIndex !== undefined
                  ? String(effectiveTargetIndex)
                  : ""
              }
              disabled={submitting}
              onChange={(e) => setTargetStepIndex(Number(e.target.value))}
            >
              {retryTargets.map((target) => (
                <option key={target.index} value={String(target.index)}>
                  {target.label}
                </option>
              ))}
            </select>
          </div>

          <div className="field-group">
            <span className="field-label">Retry session mode</span>
            <div className="wf-mode-segmented" role="group" aria-label="Session mode">
              <button
                type="button"
                className={`wf-mode-btn ${
                  retrySessionMode === "reuse" ? "wf-mode-btn--active" : ""
                }`}
                aria-pressed={retrySessionMode === "reuse"}
                disabled={submitting}
                onClick={() => setRetrySessionMode("reuse")}
              >
                Reuse Session
              </button>
              <button
                type="button"
                className={`wf-mode-btn ${
                  retrySessionMode === "new" ? "wf-mode-btn--active" : ""
                }`}
                aria-pressed={retrySessionMode === "new"}
                disabled={submitting}
                onClick={() => setRetrySessionMode("new")}
              >
                New Session
              </button>
            </div>
          </div>

          <div className="action-btn-row">
            <button
              type="button"
              className="btn"
              disabled={submitting}
              onClick={() => setShowRetry(false)}
            >
              Close
            </button>
            <button
              type="button"
              className="btn btn--primary"
              disabled={submitting}
              onClick={() => void submitDecision("retry")}
            >
              {submitting ? "Submitting..." : "↺ Confirm Retry"}
            </button>
          </div>
        </div>
      )}

      {confirmCancel && (
        <div
          className="inline-confirm-box"
          role="alertdialog"
          aria-label="Confirm Cancel Workflow"
        >
          <span className="inline-confirm-title">
            Cancel workflow "{run.name || run.id}" at this step?
          </span>
          <div className="action-btn-row">
            <button
              type="button"
              className="btn"
              disabled={submitting}
              onClick={() => setConfirmCancel(false)}
            >
              Back
            </button>
            <button
              type="button"
              className="btn btn--danger"
              disabled={submitting}
              onClick={() => void submitDecision("cancel")}
            >
              {submitting ? "Cancelling..." : "Confirm Cancel"}
            </button>
          </div>
        </div>
      )}

      <div className="wf-checkpoint-actions">
        <button
          type="button"
          className="btn btn--allow wf-checkpoint-approve-btn"
          disabled={submitting}
          onClick={() => void submitDecision("continue")}
        >
          {submitting ? "..." : "✓ Approve & Continue"}
        </button>

        {retryTargets.length > 0 && (
          <button
            type="button"
            className="btn"
            disabled={submitting}
            aria-expanded={showRetry}
            onClick={() => {
              setConfirmCancel(false);
              setShowRetry((prev) => !prev);
            }}
          >
            ↺ Retry
          </button>
        )}

        <button
          type="button"
          className="btn btn--danger"
          disabled={submitting}
          onClick={() => {
            setShowRetry(false);
            setConfirmCancel(true);
          }}
        >
          ■ Cancel
        </button>

        {onOpenSession && run.currentSessionId?.trim() && (
          <button
            type="button"
            className="btn btn--subagent"
            disabled={submitting}
            onClick={() => onOpenSession(run.currentSessionId!)}
          >
            Open Session →
          </button>
        )}
      </div>
    </section>
  );
}
