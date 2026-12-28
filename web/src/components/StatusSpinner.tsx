import type { SessionStatus } from "../types";

export interface StatusSpinnerProps {
  status: SessionStatus;
  waitingSubagents?: boolean;
  size?: "sm" | "md";
}

export function StatusSpinner({
  status,
  waitingSubagents = false,
  size = "md",
}: StatusSpinnerProps) {
  const sizeClass = size === "sm" ? " status-spinner--sm" : "";

  if (status === "waiting_permission") {
    return (
      <span
        className={`status-spinner status-spinner-warn${sizeClass}`}
        role="status"
        aria-label="Needs approval"
        title="Needs approval"
        data-status="waiting_permission"
      />
    );
  }

  if (status === "running") {
    if (waitingSubagents) {
      return (
        <span
          className={`status-spinner status-spinner-subagent${sizeClass}`}
          role="status"
          aria-label="Waiting for subagents"
          title="Waiting for subagents"
          data-status="waiting_subagent"
        />
      );
    }
    return (
      <span
        className={`status-spinner status-spinner-run${sizeClass}`}
        role="status"
        aria-label="Running"
        title="Running"
        data-status="running"
      />
    );
  }

  if (status === "error") {
    return (
      <span className="status-pill status-pill--error" role="status">
        <span className="status-dot" />
        <span>Error</span>
      </span>
    );
  }

  return null;
}
