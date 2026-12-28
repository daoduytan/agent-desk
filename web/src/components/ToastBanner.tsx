import type { KeyboardEvent } from "react";
import type { ToastNotice } from "../lib/notifications";

interface ToastBannerProps {
  toast: ToastNotice | null;
  onOpen: (toast: ToastNotice) => void;
  onDismiss: () => void;
}

function toastKindLabel(kind: ToastNotice["kind"]): string {
  switch (kind) {
    case "done":
      return "Done";
    case "warn":
      return "Approval needed";
    case "error":
      return "Error";
  }
}

export function ToastBanner({ toast, onOpen, onDismiss }: ToastBannerProps) {
  if (!toast) return null;

  const handleKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      onOpen(toast);
    }
  };

  return (
    <div
      className={`toast-banner toast-banner--${toast.kind}`}
      role="status"
      aria-live="polite"
    >
      <div
        className="toast-body"
        role="button"
        tabIndex={0}
        onClick={() => onOpen(toast)}
        onKeyDown={handleKeyDown}
      >
        <div className="toast-head">
          <span
            className={`toast-dot toast-dot--${toast.kind}`}
            aria-hidden="true"
          />
          <span className="toast-kind">{toastKindLabel(toast.kind)}</span>
          <span aria-hidden="true">·</span>
          <span className="toast-project">{toast.projectName}</span>
        </div>
        <div className="toast-title">{toast.title}</div>
        {toast.message && <div className="toast-message">{toast.message}</div>}
      </div>
      <button
        type="button"
        className="toast-close"
        aria-label="Dismiss notification"
        title="Close"
        onClick={onDismiss}
      >
        ×
      </button>
    </div>
  );
}
