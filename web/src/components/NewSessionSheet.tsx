import { useEffect, useRef, useState, type FormEvent } from "react";
import { createSession } from "../api";
import type { AgentModelInfo, Project } from "../types";

interface NewSessionSheetProps {
  open: boolean;
  projects: Project[];
  availableModels: AgentModelInfo[];
  defaultModelId: string | null;
  pendingCreateError: string | null;
  onClearPendingCreateError: () => void;
  onMarkSubmitting: (active: boolean) => void;
  onClose: () => void;
}

export function NewSessionSheet({
  open,
  projects,
  availableModels,
  defaultModelId,
  pendingCreateError,
  onClearPendingCreateError,
  onMarkSubmitting,
  onClose,
}: NewSessionSheetProps) {
  const [workspacePath, setWorkspacePath] = useState("");
  const [model, setModel] = useState("");
  const [prompt, setPrompt] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [localError, setLocalError] = useState<string | null>(null);
  const wasOpenRef = useRef(false);
  const projectsRef = useRef(projects);
  projectsRef.current = projects;

  useEffect(() => {
    const wasOpen = wasOpenRef.current;
    wasOpenRef.current = open;
    if (open && !wasOpen) {
      setLocalError(null);
      setSubmitting(false);
      const defaultPath = projectsRef.current[0]?.path ?? "";
      setWorkspacePath((prev) => (prev.trim().length > 0 ? prev : defaultPath));
    }
  }, [open]);

  useEffect(() => {
    if (pendingCreateError) {
      setSubmitting(false);
      onMarkSubmitting(false);
    }
  }, [pendingCreateError, onMarkSubmitting]);

  if (!open) return null;

  const displayedError = localError ?? pendingCreateError;

  const handleSubmit = async (event: FormEvent) => {
    event.preventDefault();
    const ws = workspacePath.trim();
    const trimmedPrompt = prompt.trim();
    if (!ws) {
      setLocalError("Vui lòng chọn dự án hoặc nhập đường dẫn workspace.");
      return;
    }
    if (!trimmedPrompt) {
      setLocalError("Vui lòng nhập yêu cầu ban đầu.");
      return;
    }

    setSubmitting(true);
    setLocalError(null);
    onClearPendingCreateError();
    onMarkSubmitting(true);

    try {
      await createSession({
        workspacePath: ws,
        prompt: trimmedPrompt,
        model: model || undefined,
      });
      setPrompt("");
    } catch (err) {
      setSubmitting(false);
      onMarkSubmitting(false);
      setLocalError(
        err instanceof Error ? err.message : "Không thể tạo phiên mới."
      );
    }
  };

  return (
    <div
      className="sheet-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget && !submitting) onClose();
      }}
    >
      <div className="sheet" role="dialog" aria-label="Tạo phiên Antigravity mới">
        <div className="sheet-handle" />
        <div className="sheet-header">
          <h3 className="sheet-title">Tạo phiên mới</h3>
          <button
            type="button"
            className="icon-btn"
            aria-label="Đóng"
            disabled={submitting}
            onClick={onClose}
          >
            ×
          </button>
        </div>

        <form className="sheet-body" onSubmit={handleSubmit}>
          {displayedError && (
            <div className="banner banner--error" style={{ margin: 0 }}>
              <span>{displayedError}</span>
            </div>
          )}

          {projects.length > 0 && (
            <div className="field-group">
              <span className="field-label">Chọn nhanh dự án</span>
              <div className="chip-row">
                {projects.map((proj) => (
                  <button
                    key={proj.id || proj.path}
                    type="button"
                    className={`chip ${
                      workspacePath === proj.path ? "chip--active" : ""
                    }`}
                    disabled={submitting}
                    onClick={() => setWorkspacePath(proj.path)}
                  >
                    {proj.name || proj.path}
                  </button>
                ))}
              </div>
            </div>
          )}

          <div className="field-group">
            <label className="field-label" htmlFor="new-ws-path">
              Đường dẫn Workspace trên Mac
            </label>
            <input
              id="new-ws-path"
              className="text-input mono"
              type="text"
              placeholder="/Users/.../my-project"
              value={workspacePath}
              onChange={(e) => setWorkspacePath(e.target.value)}
              disabled={submitting}
            />
          </div>

          {availableModels.length > 0 && (
            <div className="field-group">
              <label className="field-label" htmlFor="new-model-select">
                Model (tùy chọn)
              </label>
              <select
                id="new-model-select"
                className="select-input"
                value={model}
                onChange={(e) => setModel(e.target.value)}
                disabled={submitting}
              >
                <option value="">
                  Mặc định{defaultModelId ? ` (${defaultModelId})` : ""}
                </option>
                {availableModels.map((m) => (
                  <option key={m.id} value={m.id}>
                    {m.name}
                  </option>
                ))}
              </select>
            </div>
          )}

          <div className="field-group">
            <label className="field-label" htmlFor="new-prompt">
              Prompt ban đầu
            </label>
            <textarea
              id="new-prompt"
              className="text-area"
              rows={4}
              placeholder="Mô tả công việc bạn muốn Antigravity thực hiện..."
              value={prompt}
              onChange={(e) => setPrompt(e.target.value)}
              disabled={submitting}
            />
          </div>

          <button
            type="submit"
            className="btn btn--primary"
            disabled={
              submitting ||
              workspacePath.trim().length === 0 ||
              prompt.trim().length === 0
            }
          >
            {submitting ? "Đang khởi tạo phiên..." : "Bắt đầu phiên"}
          </button>
        </form>
      </div>
    </div>
  );
}
