import { useEffect, useMemo, useState } from "react";
import {
  ApiError,
  deleteAutomation,
  formatApiError,
  listAutomations,
  runAutomationNow,
  updateAutomation,
} from "../api";
import {
  automationRunStatusLabel,
  automationRunTriggerLabel,
  countEnabledAutomations,
  formatAutomationDateTime,
  formatAutomationNextRunLabel,
  formatAutomationSchedule,
  hasEnabledAutomation,
} from "../lib/automations";
import {
  type AutomationJob,
  type AutomationRun,
  type AutomationRunStatus,
} from "../types";

const AUTOMATION_HISTORY_PREVIEW_LIMIT = 10;

function runStatusPillClass(status: AutomationRunStatus): string {
  switch (status) {
    case "dispatching":
      return "wf-pill--running";
    case "triggered":
      return "wf-pill--completed";
    case "skipped":
      return "wf-pill--step-skipped";
    case "failed":
      return "wf-pill--failed";
    default:
      return "wf-pill--step-pending";
  }
}

export interface AutomationSchedulesTabProps {
  jobs: AutomationJob[];
  runs: AutomationRun[];
  keepAwake: boolean;
  onEnableKeepAwake: () => void;
  onRefresh: () => Promise<void> | void;
  onOpenSession: (sessionId: string) => void;
  onOpenWorkflowRun: (runId: string) => void;
  onCreateJob: () => void;
  onEditJob: (job: AutomationJob) => void;
}

export function AutomationSchedulesTab({
  jobs,
  runs,
  keepAwake,
  onEnableKeepAwake,
  onRefresh,
  onOpenSession,
  onOpenWorkflowRun,
  onCreateJob,
  onEditJob,
}: AutomationSchedulesTabProps) {
  const [engineAvailable, setEngineAvailable] = useState<boolean | null>(null);
  const [busyJobId, setBusyJobId] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [confirmJob, setConfirmJob] = useState<AutomationJob | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [expandedJobId, setExpandedJobId] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void (async () => {
      try {
        await listAutomations();
        if (!cancelled) setEngineAvailable(true);
      } catch (err) {
        if (cancelled) return;
        if (err instanceof ApiError) {
          setEngineAvailable(false);
        } else {
          // Network hiccup: keep optimistic and let /api/state data render.
          setEngineAvailable(true);
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  const runsByJobId = useMemo(() => {
    const map = new Map<string, AutomationRun[]>();
    for (const run of runs) {
      const list = map.get(run.jobId) ?? [];
      list.push(run);
      map.set(run.jobId, list);
    }
    for (const list of map.values()) {
      list.sort((a, b) => b.startedAt - a.startedAt);
    }
    return map;
  }, [runs]);

  const sortedJobs = useMemo(
    () =>
      [...jobs].sort(
        (a, b) =>
          Number(b.enabled) - Number(a.enabled) || a.name.localeCompare(b.name)
      ),
    [jobs]
  );

  const showKeepAwakeBanner = hasEnabledAutomation(jobs) && !keepAwake;

  const handleToggleEnabled = async (job: AutomationJob) => {
    if (busyJobId) return;
    setBusyJobId(job.id);
    setActionError(null);
    try {
      await updateAutomation(job.id, { enabled: !job.enabled });
      await onRefresh();
    } catch (err) {
      setActionError(
        formatApiError(err, "Failed to update schedule status.")
      );
    } finally {
      setBusyJobId(null);
    }
  };

  const handleRunNow = async (job: AutomationJob) => {
    if (busyJobId) return;
    setBusyJobId(job.id);
    setActionError(null);
    try {
      await runAutomationNow(job.id);
      await onRefresh();
    } catch (err) {
      setActionError(formatApiError(err, "Failed to run schedule now."));
    } finally {
      setBusyJobId(null);
    }
  };

  const handleConfirmDelete = async () => {
    if (!confirmJob || deleting) return;
    setDeleting(true);
    setActionError(null);
    try {
      await deleteAutomation(confirmJob.id);
      setConfirmJob(null);
      await onRefresh();
    } catch (err) {
      setActionError(formatApiError(err, "Failed to delete schedule."));
      setConfirmJob(null);
    } finally {
      setDeleting(false);
    }
  };

  const renderRunRow = (run: AutomationRun, job: AutomationJob) => {
    const statusLabel = automationRunStatusLabel(run.status);
    return (
      <li key={run.id} className="auto-run-row">
        <div className="auto-run-head">
          <span
            className={`wf-pill ${runStatusPillClass(run.status)}`}
          >
            {statusLabel}
          </span>
          <span className="auto-run-meta">
            {automationRunTriggerLabel(run.triggerSource)} ·{" "}
            {formatAutomationDateTime(run.startedAt)}
          </span>
        </div>
        {run.skipReason && (
          <div className="auto-run-note">Skipped: {run.skipReason}</div>
        )}
        {run.message && (
          <div className="auto-run-note auto-run-note--muted">
            {run.message}
          </div>
        )}
        <div className="auto-run-links">
          {run.sessionId && (
            <button
              type="button"
              className="inline-link-btn"
              onClick={() => onOpenSession(run.sessionId as string)}
            >
              Open Session →
            </button>
          )}
          {run.workflowRunId && (
            <button
              type="button"
              className="inline-link-btn"
              onClick={() =>
                onOpenWorkflowRun(run.workflowRunId as string)
              }
            >
              View Workflow →
            </button>
          )}
          {!run.sessionId &&
            !run.workflowRunId &&
            !run.skipReason &&
            !run.message &&
            <span className="auto-run-note auto-run-note--muted">
              No additional details.
            </span>}
        </div>
        <span className="auto-run-job-id">job: {job.id.slice(0, 8)}</span>
      </li>
    );
  };

  if (engineAvailable === false) {
    return (
      <div className="auto-schedules">
        <div className="empty-state">
          <div className="empty-state-title">
            Scheduler Unavailable
          </div>
          <div className="empty-state-desc">
            The local server has not initialized AutomationEngine (database
            configuration missing). Existing schedules remain stored in the
            database and will resume once the engine is enabled.
          </div>
          <div className="action-btn-row" style={{ justifyContent: "center" }}>
            <button
              type="button"
              className="btn"
              onClick={() => void onRefresh()}
            >
              Retry
            </button>
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className="auto-schedules">
      {showKeepAwakeBanner && (
        <div className="banner banner--warn auto-keep-awake-banner">
          <span>
            {countEnabledAutomations(jobs)} schedule(s) enabled while Keep-Awake
            is off — your Mac may sleep and delay scheduled runs.
          </span>
          <button
            type="button"
            className="btn btn--sm btn--primary"
            onClick={onEnableKeepAwake}
          >
            Enable Keep-Awake
          </button>
        </div>
      )}

      {actionError && (
        <div className="banner banner--error" role="alert">
          <span>{actionError}</span>
        </div>
      )}

      <div className="inbox-controls">
        <button
          type="button"
          className="btn btn--primary"
          onClick={onCreateJob}
        >
          + New Schedule
        </button>
        <button
          type="button"
          className="icon-btn"
          aria-label="Refresh"
          title="Refresh"
          onClick={() => void onRefresh()}
        >
          ↻
        </button>
      </div>

      {sortedJobs.length === 0 ? (
        <div className="empty-state">
          <div className="empty-state-title">No automation schedules yet</div>
          <div className="empty-state-desc">
            Create a schedule to automatically run a session or workflow on a
            timer — e.g. check pull requests every morning or summarize periodic
            tasks.
          </div>
          <div className="action-btn-row" style={{ justifyContent: "center" }}>
            <button
              type="button"
              className="btn btn--primary"
              onClick={onCreateJob}
            >
              + Create First Schedule
            </button>
          </div>
        </div>
      ) : (
        <ul className="auto-job-list">
          {sortedJobs.map((job) => {
            const jobRuns = runsByJobId.get(job.id) ?? [];
            const lastRun = jobRuns[0] ?? null;
            const historyRuns = jobRuns.slice(
              0,
              AUTOMATION_HISTORY_PREVIEW_LIMIT
            );
            const expanded = expandedJobId === job.id;
            const busy = busyJobId === job.id;
            const scheduleLabel = formatAutomationSchedule(job.schedule);
            const nextRunLabel = formatAutomationNextRunLabel(job);
            const actionLabel =
              job.action?.kind === "workflow"
                ? `Workflow: ${job.action.templateName || job.action.templateId || "?"}`
                : job.action?.sessionMode === "existing"
                  ? "Existing session"
                  : "New session";

            return (
              <li key={job.id} className="wf-card auto-job-card">
                <div className="auto-job-head">
                  <div className="auto-job-title-wrap">
                    <span className="auto-job-name">{job.name}</span>
                    <span className="auto-job-schedule">{scheduleLabel}</span>
                  </div>
                  <button
                    type="button"
                    role="switch"
                    aria-checked={Boolean(job.enabled)}
                    aria-label={`Toggle schedule ${job.name}`}
                    className={`toggle-switch ${
                      job.enabled ? "toggle-switch--on" : ""
                    }`}
                    disabled={busy}
                    onClick={() => void handleToggleEnabled(job)}
                  >
                    <span className="toggle-knob" />
                  </button>
                </div>

                <div className="auto-job-meta">
                  <span className="auto-job-action">{actionLabel}</span>
                  {job.action?.projectName && (
                    <span className="auto-job-project">
                      · {job.action.projectName}
                    </span>
                  )}
                </div>

                <div className="auto-job-status">
                  <span className="auto-job-next">
                    {job.enabled
                      ? nextRunLabel
                      : "Disabled — schedule paused."}
                  </span>
                  {lastRun && (
                    <span className="auto-job-last">
                      Last run:{" "}
                      <span
                        className={`wf-pill ${runStatusPillClass(
                          lastRun.status
                        )}`}
                      >
                        {automationRunStatusLabel(lastRun.status)}
                      </span>{" "}
                      {formatAutomationDateTime(lastRun.startedAt)}
                    </span>
                  )}
                </div>

                {lastRun?.message && (
                  <div className="auto-run-note auto-run-note--muted">
                    {lastRun.message}
                  </div>
                )}

                <div className="auto-job-links">
                  {lastRun?.sessionId && (
                    <button
                      type="button"
                      className="inline-link-btn"
                      onClick={() =>
                        onOpenSession(lastRun.sessionId as string)
                      }
                    >
                      Open Session →
                    </button>
                  )}
                  {lastRun?.workflowRunId && (
                    <button
                      type="button"
                      className="inline-link-btn"
                      onClick={() =>
                        onOpenWorkflowRun(lastRun.workflowRunId as string)
                      }
                    >
                      View Workflow →
                    </button>
                  )}
                  {jobRuns.length > 0 && (
                    <button
                      type="button"
                      className="inline-link-btn"
                      onClick={() =>
                        setExpandedJobId(expanded ? null : job.id)
                      }
                    >
                      {expanded
                        ? "Hide history"
                        : `History (${jobRuns.length})`}
                    </button>
                  )}
                </div>

                {expanded && historyRuns.length > 0 && (
                  <ul className="auto-history-list">
                    {historyRuns.map((run) => renderRunRow(run, job))}
                  </ul>
                )}

                <div className="auto-job-actions">
                  <button
                    type="button"
                    className="btn btn--sm"
                    disabled={busy}
                    onClick={() => void handleRunNow(job)}
                  >
                    {busy ? "Running..." : "Run Now"}
                  </button>
                  <button
                    type="button"
                    className="btn btn--sm"
                    disabled={busy}
                    onClick={() => onEditJob(job)}
                  >
                    Edit
                  </button>
                  <button
                    type="button"
                    className="btn btn--sm btn--danger"
                    disabled={busy}
                    onClick={() => setConfirmJob(job)}
                  >
                    Delete
                  </button>
                </div>
              </li>
            );
          })}
        </ul>
      )}

      {confirmJob && (
        <div
          className="sheet-backdrop"
          onClick={(e) => {
            if (e.target === e.currentTarget && !deleting) {
              setConfirmJob(null);
            }
          }}
        >
          <div
            className="sheet"
            role="dialog"
            aria-modal="true"
            aria-label="Confirm delete schedule"
          >
            <div className="sheet-handle" />
            <div className="sheet-header">
              <h3 className="sheet-title">Delete Schedule?</h3>
              <button
                type="button"
                className="icon-btn"
                aria-label="Close"
                disabled={deleting}
                onClick={() => setConfirmJob(null)}
              >
                ×
              </button>
            </div>
            <div className="sheet-body">
              <p className="setting-hint" style={{ margin: 0 }}>
                Schedule “{confirmJob.name}” will be permanently deleted. Past
                run records will remain in history.
              </p>
              <div className="action-btn-row">
                <button
                  type="button"
                  className="btn"
                  disabled={deleting}
                  onClick={() => setConfirmJob(null)}
                >
                  Cancel
                </button>
                <button
                  type="button"
                  className="btn btn--danger"
                  disabled={deleting}
                  onClick={() => void handleConfirmDelete()}
                >
                  {deleting ? "Deleting..." : "Delete Schedule"}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
