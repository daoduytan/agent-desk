import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
  type KeyboardEvent,
} from "react";
import { createSession, formatApiError } from "../api";
import {
  normalizePathForCompare,
  sessionDisplayTitle,
  sortSessionGroups,
  type AgentModelInfo,
  type Project,
  type Session,
  type SessionGroup,
} from "../types";

interface NewSessionSheetProps {
  open: boolean;
  projects: Project[];
  groups: SessionGroup[];
  availableModels: AgentModelInfo[];
  defaultModelId: string | null;
  presetParentSession?: Session | null;
  initialWorkspacePath?: string;
  initialGroupId?: string;
  pendingCreateError: string | null;
  onClearPendingCreateError: () => void;
  onMarkSubmitting: (active: boolean) => void;
  onClose: () => void;
}

export function NewSessionSheet({
  open,
  projects,
  groups,
  availableModels,
  defaultModelId,
  presetParentSession = null,
  initialWorkspacePath,
  initialGroupId,
  pendingCreateError,
  onClearPendingCreateError,
  onMarkSubmitting,
  onClose,
}: NewSessionSheetProps) {
  const [workspacePath, setWorkspacePath] = useState("");
  const [groupId, setGroupId] = useState("");
  const [model, setModel] = useState("");
  const [prompt, setPrompt] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [localError, setLocalError] = useState<string | null>(null);
  const wasOpenRef = useRef(false);
  const wsComposingRef = useRef(false);
  const projectsRef = useRef(projects);
  projectsRef.current = projects;

  useEffect(() => {
    const wasOpen = wasOpenRef.current;
    wasOpenRef.current = open;
    if (open && !wasOpen) {
      setLocalError(null);
      setSubmitting(false);
      wsComposingRef.current = false;
      if (presetParentSession) {
        const parentWs = presetParentSession.workspacePath.trim();
        const fallbackProj = projectsRef.current.find(
          (p) =>
            p.name.trim().toLowerCase() ===
            presetParentSession.projectName.trim().toLowerCase()
        );
        setWorkspacePath(parentWs || fallbackProj?.path || "");
        setGroupId("");
      } else {
        const defaultPath = projectsRef.current[0]?.path ?? "";
        const initialWs = initialWorkspacePath?.trim() ?? "";
        if (initialWs.length > 0) {
          setWorkspacePath(initialWs);
        } else if (defaultPath.length > 0) {
          setWorkspacePath(defaultPath);
        } else {
          setWorkspacePath((prev) => prev.trim());
        }
        setGroupId(initialGroupId?.trim() ?? "");
      }
    }
  }, [open, presetParentSession, initialWorkspacePath, initialGroupId]);

  useEffect(() => {
    if (pendingCreateError) {
      setSubmitting(false);
      onMarkSubmitting(false);
    }
  }, [pendingCreateError, onMarkSubmitting]);

  const matchedProject = useMemo(() => {
    const ws = normalizePathForCompare(workspacePath);
    if (!ws) return null;
    return (
      projects.find((p) => normalizePathForCompare(p.path) === ws) ?? null
    );
  }, [projects, workspacePath]);

  const projectGroups = useMemo(() => {
    if (presetParentSession || !matchedProject) return [];
    return sortSessionGroups(
      groups.filter((g) => g.projectId === matchedProject.id)
    );
  }, [presetParentSession, matchedProject, groups]);

  useEffect(() => {
    if (groupId && !projectGroups.some((g) => g.id === groupId)) {
      setGroupId("");
    }
  }, [groupId, projectGroups]);

  if (!open) return null;

  const displayedError = localError ?? pendingCreateError;
  const isSubSession = Boolean(presetParentSession);
  const parentTitle = presetParentSession
    ? sessionDisplayTitle(presetParentSession)
    : "";

  const handleWorkspaceKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key !== "Enter") return;
    if (
      e.nativeEvent.isComposing ||
      e.keyCode === 229 ||
      wsComposingRef.current
    ) {
      e.preventDefault();
    }
  };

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
        parentSessionId: presetParentSession
          ? presetParentSession.id
          : undefined,
        groupId: !presetParentSession && groupId ? groupId : undefined,
      });
      setPrompt("");
    } catch (err) {
      setSubmitting(false);
      onMarkSubmitting(false);
      setLocalError(formatApiError(err, "Không thể tạo phiên mới."));
    }
  };

  return (
    <div
      className="sheet-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget && !submitting) onClose();
      }}
    >
      <div
        className="sheet"
        role="dialog"
        aria-label={
          isSubSession ? "Tạo phiên con mới" : "Tạo phiên Antigravity mới"
        }
      >
        <div className="sheet-handle" />
        <div className="sheet-header">
          <h3 className="sheet-title">
            {isSubSession ? "Tạo phiên con mới" : "Tạo phiên mới"}
          </h3>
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

          {isSubSession && (
            <div className="banner banner--info" style={{ margin: 0 }}>
              <span>
                ↳ Phiên con của <strong>{parentTitle}</strong>
              </span>
            </div>
          )}

          {!isSubSession && projects.length > 0 && (
            <div className="field-group">
              <span className="field-label">Chọn nhanh dự án</span>
              <div className="chip-row">
                {projects.map((proj) => (
                  <button
                    key={proj.id || proj.path}
                    type="button"
                    className={`chip ${
                      normalizePathForCompare(workspacePath) ===
                      normalizePathForCompare(proj.path)
                        ? "chip--active"
                        : ""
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
              onCompositionStart={() => {
                wsComposingRef.current = true;
              }}
              onCompositionEnd={() => {
                wsComposingRef.current = false;
              }}
              onBlur={() => {
                wsComposingRef.current = false;
              }}
              onKeyDown={handleWorkspaceKeyDown}
              onChange={(e) => setWorkspacePath(e.target.value)}
              disabled={submitting || isSubSession}
            />
            {isSubSession && (
              <span className="detail-header-hint">
                Workspace được khóa theo phiên cha.
              </span>
            )}
          </div>

          {!isSubSession && projectGroups.length > 0 && (
            <div className="field-group">
              <label className="field-label" htmlFor="new-group-select">
                Nhóm (tùy chọn)
              </label>
              <select
                id="new-group-select"
                className="select-input"
                value={groupId}
                onChange={(e) => setGroupId(e.target.value)}
                disabled={submitting}
              >
                <option value="">Không thuộc nhóm</option>
                {projectGroups.map((grp) => (
                  <option key={grp.id} value={grp.id}>
                    {grp.name}
                  </option>
                ))}
              </select>
            </div>
          )}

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
            {submitting
              ? "Đang khởi tạo phiên..."
              : isSubSession
                ? "Bắt đầu phiên con"
                : "Bắt đầu phiên"}
          </button>
        </form>
      </div>
    </div>
  );
}
