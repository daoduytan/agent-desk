import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
  type KeyboardEvent,
} from "react";
import { formatApiError, startWorkflowRun } from "../api";
import {
  buildStartWorkflowRunInput,
  collectWorkflowProjectOptions,
  getActiveWorkflowForSession,
  makeDefaultStepSpec,
  usesTemplateVariables,
  workflowStepDisplayTitle,
} from "../lib/workflows";
import {
  countUnicodeChars,
  MAX_WORKFLOW_NAME_CHARS,
  normalizePathForCompare,
  normalizeProjectKey,
  sessionDisplayTitle,
  type AgentModelInfo,
  type Project,
  type Session,
  type WorkflowRun,
  type WorkflowStepSpec,
  type WorkflowTemplate,
} from "../types";
import { WorkflowStepEditor } from "./WorkflowTemplateSheet";

export interface WorkflowRunSheetProps {
  open: boolean;
  templates: WorkflowTemplate[];
  runs: WorkflowRun[];
  projects: Project[];
  sessions: Session[];
  availableModels: AgentModelInfo[];
  defaultModelId: string | null;
  initialTemplateId?: string | null;
  initialAttachSessionId?: string | null;
  onStarted: (run: WorkflowRun) => Promise<void>;
  onClose: () => void;
}

export function WorkflowRunSheet({
  open,
  templates,
  runs,
  projects,
  sessions,
  availableModels,
  defaultModelId,
  initialTemplateId = null,
  initialAttachSessionId = null,
  onStarted,
  onClose,
}: WorkflowRunSheetProps) {
  const [mode, setMode] = useState<"template" | "custom">("template");
  const [templateId, setTemplateId] = useState("");
  const [name, setName] = useState("");
  const [workspacePath, setWorkspacePath] = useState("");
  const [projectName, setProjectName] = useState("");
  const [attachSessionId, setAttachSessionId] = useState("");
  const [sessionTitle, setSessionTitle] = useState("");
  const [inputTitle, setInputTitle] = useState("");
  const [inputDescription, setInputDescription] = useState("");
  const [autoApprove, setAutoApprove] = useState(false);
  const [customSteps, setCustomSteps] = useState<WorkflowStepSpec[]>(() => [
    makeDefaultStepSpec("agent_prompt"),
  ]);
  const [activeCustomStepIdx, setActiveCustomStepIdx] = useState(0);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const wasOpenRef = useRef(false);
  const composingRef = useRef(false);

  const projectOptions = useMemo(
    () => collectWorkflowProjectOptions(projects, sessions),
    [projects, sessions]
  );

  const attachableSessions = useMemo(() => {
    const targetNorm = normalizePathForCompare(workspacePath);
    return sessions
      .filter(
        (s) =>
          s.agentType === "antigravity" &&
          !s.isMultiAgent &&
          s.workspacePath.trim().length > 0
      )
      .map((sess) => {
        const inWf = Boolean(getActiveWorkflowForSession(runs, sess.id));
        const wsMatch =
          targetNorm.length > 0 &&
          normalizePathForCompare(sess.workspacePath) === targetNorm;
        const hint = inWf
          ? "đang trong workflow"
          : sess.status === "running" || sess.status === "waiting_permission"
            ? "đang chạy — sẽ đợi xong"
            : "sẵn sàng";
        return { sess, inWf, wsMatch, hint };
      })
      .sort((a, b) => {
        if (a.wsMatch !== b.wsMatch) return a.wsMatch ? -1 : 1;
        if (a.inWf !== b.inWf) return a.inWf ? 1 : -1;
        return b.sess.updatedAt - a.sess.updatedAt;
      });
  }, [sessions, runs, workspacePath]);

  useEffect(() => {
    const wasOpen = wasOpenRef.current;
    wasOpenRef.current = open;
    if (!open || wasOpen) return;

    setError(null);
    setSubmitting(false);
    composingRef.current = false;
    setName("");
    setSessionTitle("");
    setInputTitle("");
    setInputDescription("");
    setCustomSteps([makeDefaultStepSpec("agent_prompt")]);
    setActiveCustomStepIdx(0);

    const matchedAttach = initialAttachSessionId?.trim()
      ? sessions.find((s) => s.id === initialAttachSessionId.trim())
      : undefined;

    const pickedTpl =
      (initialTemplateId?.trim()
        ? templates.find((t) => t.id === initialTemplateId.trim())
        : undefined) ?? templates[0];

    if (pickedTpl) {
      setMode("template");
      setTemplateId(pickedTpl.id);
      setAutoApprove(Boolean(pickedTpl.autoApprove));
    } else {
      setMode("custom");
      setTemplateId("");
      setAutoApprove(false);
    }

    if (matchedAttach && matchedAttach.workspacePath.trim()) {
      setAttachSessionId(matchedAttach.id);
      setWorkspacePath(matchedAttach.workspacePath);
      setProjectName(matchedAttach.projectName);
    } else {
      setAttachSessionId("");
      const preferredProj = pickedTpl?.defaultProjectName?.trim() ?? "";
      const matchedProj = preferredProj
        ? projectOptions.find(
            (opt) =>
              normalizeProjectKey(opt.projectName) ===
              normalizeProjectKey(preferredProj)
          )
        : undefined;
      const fallback = matchedProj ?? projectOptions[0];
      setWorkspacePath(fallback?.workspacePath ?? "");
      setProjectName(fallback?.projectName ?? "");
    }
  }, [
    open,
    initialTemplateId,
    initialAttachSessionId,
    templates,
    sessions,
    projectOptions,
  ]);

  const selectedTemplate = useMemo(
    () => templates.find((t) => t.id === templateId) ?? null,
    [templates, templateId]
  );

  const usesVars = useMemo(() => {
    if (mode === "template") {
      return usesTemplateVariables(selectedTemplate?.steps);
    }
    return usesTemplateVariables(customSteps);
  }, [mode, selectedTemplate, customSteps]);

  if (!open) return null;

  const nameCharCount = countUnicodeChars(name.trim());
  const nameTooLong = nameCharCount > MAX_WORKFLOW_NAME_CHARS;

  const handleSelectTemplate = (nextId: string) => {
    setTemplateId(nextId);
    const tpl = templates.find((t) => t.id === nextId);
    if (!tpl) return;
    setAutoApprove(Boolean(tpl.autoApprove));
    if (!attachSessionId && tpl.defaultProjectName?.trim()) {
      const matched = projectOptions.find(
        (opt) =>
          normalizeProjectKey(opt.projectName) ===
          normalizeProjectKey(tpl.defaultProjectName ?? "")
      );
      if (matched) {
        setWorkspacePath(matched.workspacePath);
        setProjectName(matched.projectName);
      }
    }
    setError(null);
  };

  const handleSelectAttach = (nextSid: string) => {
    setAttachSessionId(nextSid);
    if (!nextSid) return;
    const sess = sessions.find((s) => s.id === nextSid);
    if (sess && sess.workspacePath.trim()) {
      setWorkspacePath(sess.workspacePath);
      setProjectName(sess.projectName);
    }
    setError(null);
  };

  const handleTextKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key !== "Enter") return;
    if (
      e.nativeEvent.isComposing ||
      e.keyCode === 229 ||
      composingRef.current
    ) {
      e.preventDefault();
    }
  };

  const handleSubmit = async (event: FormEvent) => {
    event.preventDefault();
    if (submitting) return;

    const built = buildStartWorkflowRunInput({
      mode,
      templateId,
      templates,
      customSteps,
      name,
      workspacePath,
      projectName,
      attachSessionId,
      sessionTitle,
      autoApprove,
      inputTitle,
      inputDescription,
    });
    if (built.error || !built.input) {
      setError(built.error ?? "Thông tin khởi chạy workflow chưa hợp lệ.");
      return;
    }

    setSubmitting(true);
    setError(null);
    try {
      const created = await startWorkflowRun(built.input);
      await onStarted(created);
      onClose();
    } catch (err) {
      setError(formatApiError(err, "Không thể khởi chạy Workflow."));
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div
      className="sheet-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget && !submitting) onClose();
      }}
    >
      <div className="sheet sheet--tall" role="dialog" aria-label="Chạy Workflow">
        <div className="sheet-handle" />
        <div className="sheet-header">
          <h3 className="sheet-title">Chạy Workflow</h3>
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

        <form className="sheet-body" onSubmit={(e) => void handleSubmit(e)}>
          {error && (
            <div className="banner banner--error" style={{ margin: 0 }} role="alert">
              <span>{error}</span>
            </div>
          )}

          <div className="wf-mode-segmented" role="tablist" aria-label="Nguồn bước workflow">
            <button
              type="button"
              role="tab"
              aria-selected={mode === "template"}
              className={`wf-mode-btn ${
                mode === "template" ? "wf-mode-btn--active" : ""
              }`}
              disabled={submitting}
              onClick={() => {
                setMode("template");
                if (!templateId && templates[0]) {
                  handleSelectTemplate(templates[0].id);
                }
              }}
            >
              Từ Template ({templates.length})
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={mode === "custom"}
              className={`wf-mode-btn ${
                mode === "custom" ? "wf-mode-btn--active" : ""
              }`}
              disabled={submitting}
              onClick={() => setMode("custom")}
            >
              Tạo bước nhanh
            </button>
          </div>

          {mode === "template" && (
            <div className="field-group">
              <label className="field-label" htmlFor="wf-run-tpl-select">
                Chọn Template
              </label>
              {templates.length === 0 ? (
                <p className="setting-hint">
                  Chưa có template nào — hãy chuyển sang "Tạo bước nhanh" hoặc
                  tạo Template mới trước.
                </p>
              ) : (
                <>
                  <select
                    id="wf-run-tpl-select"
                    className="select-input"
                    value={templateId}
                    disabled={submitting}
                    onChange={(e) => handleSelectTemplate(e.target.value)}
                  >
                    {templates.map((tpl) => (
                      <option key={tpl.id} value={tpl.id}>
                        {tpl.name} ({tpl.steps.length} bước)
                      </option>
                    ))}
                  </select>
                  {selectedTemplate && (
                    <div className="wf-template-preview-box">
                      {selectedTemplate.description && (
                        <div className="wf-template-preview-desc">
                          {selectedTemplate.description}
                        </div>
                      )}
                      <div className="wf-template-preview-chain">
                        {selectedTemplate.steps
                          .map((st, idx) => workflowStepDisplayTitle(st, idx))
                          .join(" → ")}
                      </div>
                    </div>
                  )}
                </>
              )}
            </div>
          )}

          <div className="field-group">
            <span className="field-label">Dự án (Workspace) *</span>
            {projectOptions.length > 0 && (
              <div className="chip-row">
                {projectOptions.map((opt) => {
                  const picked =
                    normalizePathForCompare(workspacePath) ===
                    normalizePathForCompare(opt.workspacePath);
                  return (
                    <button
                      key={opt.workspacePath}
                      type="button"
                      className={`chip ${picked ? "chip--active" : ""}`}
                      disabled={submitting}
                      onClick={() => {
                        setWorkspacePath(opt.workspacePath);
                        setProjectName(opt.projectName);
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
              aria-label="Đường dẫn Workspace"
              value={workspacePath}
              disabled={submitting}
              onKeyDown={handleTextKeyDown}
              onChange={(e) => {
                setWorkspacePath(e.target.value);
                setProjectName("");
              }}
            />
          </div>

          <div className="field-group">
            <div className="action-section-head">
              <label className="field-label" htmlFor="wf-run-name">
                Tên Run (tùy chọn)
              </label>
              <span
                className={`char-counter ${
                  nameTooLong ? "char-counter--error" : ""
                }`}
              >
                {nameCharCount}/{MAX_WORKFLOW_NAME_CHARS}
              </span>
            </div>
            <input
              id="wf-run-name"
              type="text"
              className="text-input"
              placeholder="Để trống sẽ tự đặt theo Template hoặc bước đầu..."
              value={name}
              disabled={submitting}
              onCompositionStart={() => {
                composingRef.current = true;
              }}
              onCompositionEnd={() => {
                composingRef.current = false;
              }}
              onBlur={() => {
                composingRef.current = false;
              }}
              onKeyDown={handleTextKeyDown}
              onChange={(e) => setName(e.target.value)}
            />
          </div>

          <div className="field-group">
            <label className="field-label" htmlFor="wf-run-attach">
              Gắn vào phiên hiện có (tùy chọn — tự đợi nếu phiên đang chạy)
            </label>
            <select
              id="wf-run-attach"
              className="select-input"
              value={attachSessionId}
              disabled={submitting}
              onChange={(e) => handleSelectAttach(e.target.value)}
            >
              <option value="">Không gắn (chạy độc lập)</option>
              {attachableSessions.map(({ sess, inWf, hint }) => (
                <option
                  key={sess.id}
                  value={sess.id}
                  disabled={inWf && attachSessionId !== sess.id}
                >
                  {sessionDisplayTitle(sess)} · {sess.projectName || "Workspace"} ({hint})
                </option>
              ))}
            </select>
          </div>

          <div className="field-group">
            <label className="field-label" htmlFor="wf-run-session-title">
              Tiêu đề phiên mới (tùy chọn)
            </label>
            <input
              id="wf-run-session-title"
              type="text"
              className="text-input"
              placeholder="Tiêu đề gốc cho phiên được workflow tự mở..."
              value={sessionTitle}
              disabled={submitting}
              onKeyDown={handleTextKeyDown}
              onChange={(e) => setSessionTitle(e.target.value)}
            />
          </div>

          <div
            className={`wf-vars-box ${usesVars ? "wf-vars-box--highlight" : ""}`}
          >
            <div className="action-section-head">
              <span className="field-label">
                Biến đầu vào {"{{title}}"} &amp; {"{{description}}"}
              </span>
              {usesVars && (
                <span className="wf-pill wf-pill--running">
                  Đang dùng trong prompt
                </span>
              )}
            </div>
            <input
              type="text"
              className="text-input"
              placeholder="{{title}} — Tiêu đề công việc (tùy chọn)"
              aria-label="Giá trị biến title"
              value={inputTitle}
              disabled={submitting}
              onKeyDown={handleTextKeyDown}
              onChange={(e) => setInputTitle(e.target.value)}
            />
            <textarea
              className="text-area"
              rows={2}
              placeholder="{{description}} — Mô tả chi tiết yêu cầu (tùy chọn)"
              aria-label="Giá trị biến description"
              value={inputDescription}
              disabled={submitting}
              onChange={(e) => setInputDescription(e.target.value)}
            />
          </div>

          <div className="setting-card">
            <div className="option-main">
              <span className="option-name">Tự duyệt (Auto-Approve)</span>
              <span className="option-desc">
                Tự động duyệt quyền trong các bước của workflow này (không lưu
                cứng vào phiên).
              </span>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={autoApprove}
              aria-label="Tự duyệt cho workflow run"
              className={`toggle-switch ${
                autoApprove ? "toggle-switch--on" : ""
              }`}
              disabled={submitting}
              onClick={() => setAutoApprove((prev) => !prev)}
            >
              <span className="toggle-knob" />
            </button>
          </div>

          {mode === "custom" && (
            <WorkflowStepEditor
              steps={customSteps}
              activeStepIndex={activeCustomStepIdx}
              onSelectStep={setActiveCustomStepIdx}
              onChangeSteps={(next, nextIdx) => {
                setCustomSteps(next);
                if (nextIdx !== undefined) setActiveCustomStepIdx(nextIdx);
              }}
              availableModels={availableModels}
              defaultModelId={defaultModelId}
              disabled={submitting}
              idPrefix="wf-run-custom"
              attachmentMode="full"
              workspacePath={workspacePath}
            />
          )}

          <div className="action-btn-row">
            <button
              type="button"
              className="btn"
              disabled={submitting}
              onClick={onClose}
            >
              Hủy
            </button>
            <button
              type="submit"
              className="btn btn--primary"
              disabled={submitting || nameTooLong}
            >
              {submitting ? "Đang khởi chạy..." : "▶ Bắt đầu chạy"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
