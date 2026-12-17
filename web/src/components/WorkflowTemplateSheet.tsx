import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
  type KeyboardEvent,
} from "react";
import {
  createWorkflowTemplate,
  formatApiError,
  updateWorkflowTemplate,
} from "../api";
import {
  appendVariableToken,
  buildWorkflowTemplateInput,
  collectWorkflowProjectOptions,
  makeDefaultStepSpec,
  sanitizeStepsForTemplate,
  WORKFLOW_TEMPLATE_VARIABLES,
  workflowSessionModeLabel,
  workflowStepDisplayTitle,
  workflowStepKindLabel,
  type WorkflowTargetSession,
} from "../lib/workflows";
import {
  countUnicodeChars,
  MAX_WORKFLOW_NAME_CHARS,
  normalizeProjectKey,
  sessionDisplayTitle,
  type AgentModelInfo,
  type Project,
  type Session,
  type WorkflowSessionMode,
  type WorkflowStepKind,
  type WorkflowStepSpec,
  type WorkflowTemplate,
} from "../types";

export interface WorkflowStepEditorProps {
  steps: WorkflowStepSpec[];
  lockedSteps?: WorkflowStepSpec[];
  activeStepIndex: number;
  onSelectStep: (idx: number) => void;
  onChangeSteps: (next: WorkflowStepSpec[], nextActiveIdx?: number) => void;
  availableModels: AgentModelInfo[];
  defaultModelId: string | null;
  disabled: boolean;
  idPrefix: string;
  allowExistingSession?: boolean;
  targetSessions?: WorkflowTargetSession[];
  minSteps?: number;
  maxSteps?: number;
  emptyHint?: string;
}

const EDITABLE_SESSION_MODES: readonly WorkflowSessionMode[] = [
  "continue",
  "new",
  "new_sub",
];

const EXISTING_SESSION_MODES: readonly WorkflowSessionMode[] = [
  "continue",
  "new",
  "new_sub",
  "existing",
];

function guardImeEnterKeyDown(e: KeyboardEvent<HTMLInputElement>): void {
  if (e.key === "Enter" && (e.nativeEvent.isComposing || e.keyCode === 229)) {
    e.preventDefault();
  }
}

export function WorkflowStepEditor({
  steps,
  lockedSteps = [],
  activeStepIndex,
  onSelectStep,
  onChangeSteps,
  availableModels,
  defaultModelId,
  disabled,
  idPrefix,
  allowExistingSession = false,
  targetSessions = [],
  minSteps: minStepsProp,
  maxSteps,
  emptyHint,
}: WorkflowStepEditorProps) {
  const lockedCount = lockedSteps.length;
  const minSteps = minStepsProp ?? (lockedCount > 0 ? 0 : 1);
  const addDisabled =
    disabled || (maxSteps !== undefined && steps.length >= maxSteps);
  const safeActiveIdx =
    activeStepIndex >= 0 && activeStepIndex < steps.length ? activeStepIndex : 0;
  const activeStep = steps[safeActiveIdx];
  const promptRef = useRef<HTMLTextAreaElement | null>(null);

  const addStep = (kind: WorkflowStepKind) => {
    const next = [...steps, makeDefaultStepSpec(kind)];
    onChangeSteps(next, next.length - 1);
  };

  const removeStep = (idx: number) => {
    if (steps.length <= minSteps || idx < 0 || idx >= steps.length) return;
    const next = steps.filter((_, i) => i !== idx);
    let nextActive = safeActiveIdx;
    if (next.length === 0) {
      nextActive = 0;
    } else if (nextActive >= next.length) {
      nextActive = next.length - 1;
    } else if (nextActive > idx) {
      nextActive -= 1;
    }
    onChangeSteps(next, nextActive);
  };

  const moveStep = (idx: number, delta: -1 | 1) => {
    const target = idx + delta;
    if (target < 0 || target >= steps.length) return;
    const next = [...steps];
    const tmp = next[idx];
    next[idx] = next[target];
    next[target] = tmp;
    let nextActive = safeActiveIdx;
    if (safeActiveIdx === idx) nextActive = target;
    else if (safeActiveIdx === target) nextActive = idx;
    onChangeSteps(next, nextActive);
  };

  const patchActiveStep = (patch: Partial<WorkflowStepSpec>) => {
    const next = steps.map((st, idx) =>
      idx === safeActiveIdx ? { ...st, ...patch } : st
    );
    onChangeSteps(next);
  };

  const insertVariable = (token: string) => {
    if (!activeStep || activeStep.kind !== "agent_prompt") return;
    const nextPrompt = appendVariableToken(activeStep.prompt ?? "", token);
    patchActiveStep({ prompt: nextPrompt });
    window.setTimeout(() => promptRef.current?.focus(), 30);
  };

  const customModel = activeStep?.model?.trim() ?? "";
  const hasUnknownModel =
    customModel.length > 0 &&
    !availableModels.some((m) => m.id === customModel);

  return (
    <div className="wf-step-editor">
      {lockedCount > 0 && (
        <div className="wf-locked-steps">
          <div className="wf-locked-steps-head">
            <span className="field-label">Locked steps ({lockedCount})</span>
            <span className="wf-locked-steps-note">Đã khóa</span>
          </div>
          <div className="wf-locked-steps-list" role="list">
            {lockedSteps.map((step, idx) => (
              <div
                key={`${idPrefix}-locked-${idx}-${step.id ?? "locked"}`}
                className="wf-locked-step-row"
                role="listitem"
              >
                <span className="wf-locked-step-title">
                  {workflowStepDisplayTitle(step, idx)}
                </span>
                <span className="wf-step-kind-chip">
                  {workflowStepKindLabel(step)}
                </span>
              </div>
            ))}
          </div>
        </div>
      )}

      <div className="wf-step-editor-head">
        <span className="field-label">
          {lockedCount > 0
            ? `Bước có thể sửa (${steps.length})`
            : maxSteps !== undefined
              ? `Danh sách bước (${steps.length}/${maxSteps})`
              : `Danh sách bước (${steps.length})`}
        </span>
        <div className="wf-step-add-row">
          <button
            type="button"
            className="btn btn--sm"
            disabled={addDisabled}
            onClick={() => addStep("agent_prompt")}
          >
            + Bước Agent
          </button>
          <button
            type="button"
            className="btn btn--sm wf-btn-warn"
            disabled={addDisabled}
            onClick={() => addStep("checkpoint")}
          >
            + Checkpoint
          </button>
        </div>
      </div>

      {steps.length === 0 ? (
        <div className="wf-step-empty">
          {emptyHint ??
            "Chưa có bước đuôi nào. Thêm bước ở trên hoặc lưu để chỉ cập nhật dự án."}
        </div>
      ) : (
        <div className="wf-step-list" role="list">
          {steps.map((step, idx) => {
            const isSelected = idx === safeActiveIdx;
            const displayIdx = lockedCount + idx;
            return (
              <div
                key={`${idPrefix}-step-${idx}-${step.id ?? "draft"}`}
                className={`wf-step-row ${isSelected ? "wf-step-row--active" : ""}`}
                role="listitem"
              >
                <button
                  type="button"
                  className="wf-step-row-select"
                  onClick={() => onSelectStep(idx)}
                >
                  <span className="wf-step-row-title">
                    {workflowStepDisplayTitle(step, displayIdx)}
                  </span>
                  <span className="wf-step-kind-chip">
                    {workflowStepKindLabel(step)}
                  </span>
                </button>

                <div className="wf-step-row-controls">
                  <button
                    type="button"
                    className="wf-step-mini-btn"
                    aria-label={`Di chuyển bước ${displayIdx + 1} lên`}
                    disabled={disabled || idx === 0}
                    onClick={() => moveStep(idx, -1)}
                  >
                    ↑
                  </button>
                  <button
                    type="button"
                    className="wf-step-mini-btn"
                    aria-label={`Di chuyển bước ${displayIdx + 1} xuống`}
                    disabled={disabled || idx >= steps.length - 1}
                    onClick={() => moveStep(idx, 1)}
                  >
                    ↓
                  </button>
                  <button
                    type="button"
                    className="wf-step-mini-btn wf-step-mini-btn--danger"
                    aria-label={`Xóa bước ${displayIdx + 1}`}
                    disabled={disabled || steps.length <= minSteps}
                    onClick={() => removeStep(idx)}
                  >
                    ✕
                  </button>
                </div>
              </div>
            );
          })}
        </div>
      )}

      {activeStep && (
        <div className="wf-step-inspector">
          <div className="wf-step-inspector-title">
            Chi tiết Bước {lockedCount + safeActiveIdx + 1}
          </div>

          <div className="field-group">
            <label
              className="field-label"
              htmlFor={`${idPrefix}-step-title`}
            >
              Tiêu đề bước (tùy chọn)
            </label>
            <input
              id={`${idPrefix}-step-title`}
              type="text"
              className="text-input"
              placeholder={
                activeStep.kind === "checkpoint"
                  ? "Ví dụ: Duyệt kế hoạch trước khi code"
                  : "Ví dụ: Triển khai & chạy test"
              }
              value={activeStep.title ?? ""}
              disabled={disabled}
              onKeyDown={guardImeEnterKeyDown}
              onChange={(e) => patchActiveStep({ title: e.target.value })}
            />
          </div>

          {activeStep.kind === "agent_prompt" ? (
            <>
              <div className="field-group">
                <span className="field-label">Chế độ phiên</span>
                <div className="wf-mode-segmented" role="group" aria-label="Chế độ phiên">
                  {(allowExistingSession
                    ? EXISTING_SESSION_MODES
                    : EDITABLE_SESSION_MODES
                  ).map((mode) => {
                    const selected =
                      (activeStep.sessionMode ?? "continue") === mode;
                    return (
                      <button
                        key={mode}
                        type="button"
                        className={`wf-mode-btn ${
                          selected ? "wf-mode-btn--active" : ""
                        }`}
                        aria-pressed={selected}
                        disabled={disabled}
                        onClick={() => patchActiveStep({ sessionMode: mode })}
                      >
                        {workflowSessionModeLabel(mode)}
                      </button>
                    );
                  })}
                </div>
              </div>

              {allowExistingSession &&
                (activeStep.sessionMode ?? "continue") === "existing" && (
                  <div className="field-group">
                    <label
                      className="field-label"
                      htmlFor={`${idPrefix}-step-target-session`}
                    >
                      Phiên đích *
                    </label>
                    <select
                      id={`${idPrefix}-step-target-session`}
                      className="select-input"
                      value={activeStep.targetSessionId ?? ""}
                      disabled={disabled}
                      onChange={(e) =>
                        patchActiveStep({ targetSessionId: e.target.value })
                      }
                    >
                      <option value="">-- Chọn phiên đích --</option>
                      {targetSessions.map((item) => {
                        const label = sessionDisplayTitle(item.session);
                        const hint = item.disabledReason
                          ? ` (${item.disabledReason})`
                          : ` (${item.statusHint})`;
                        return (
                          <option
                            key={item.session.id}
                            value={item.session.id}
                            disabled={Boolean(item.disabledReason)}
                          >
                            {label}
                            {hint}
                          </option>
                        );
                      })}
                      {Boolean(activeStep.targetSessionId?.trim()) &&
                        !targetSessions.some(
                          (item) =>
                            item.session.id ===
                            activeStep.targetSessionId?.trim()
                        ) && (
                          <option value={activeStep.targetSessionId?.trim()}>
                            {activeStep.targetSessionId?.trim()} (Không rõ
                            trạng thái)
                          </option>
                        )}
                    </select>
                    {targetSessions.length === 0 && (
                      <p className="setting-hint">
                        Chưa có phiên Antigravity hợp lệ để chuyển tiếp.
                      </p>
                    )}
                  </div>
                )}

              {(!allowExistingSession ||
                (activeStep.sessionMode ?? "continue") !== "existing") &&
                (availableModels.length > 0 || hasUnknownModel) && (
                <div className="field-group">
                  <label
                    className="field-label"
                    htmlFor={`${idPrefix}-step-model`}
                  >
                    Model (tùy chọn)
                  </label>
                  <select
                    id={`${idPrefix}-step-model`}
                    className="select-input"
                    value={activeStep.model ?? ""}
                    disabled={disabled}
                    onChange={(e) => patchActiveStep({ model: e.target.value })}
                  >
                    <option value="">
                      Mặc định{defaultModelId ? ` (${defaultModelId})` : ""}
                    </option>
                    {availableModels.map((m) => (
                      <option key={m.id} value={m.id}>
                        {m.name}
                      </option>
                    ))}
                    {hasUnknownModel && (
                      <option value={customModel}>{customModel}</option>
                    )}
                  </select>
                </div>
              )}

              <div className="field-group">
                <span className="field-label">Chèn nhanh biến</span>
                <div className="chip-row">
                  {WORKFLOW_TEMPLATE_VARIABLES.map((token) => (
                    <button
                      key={token}
                      type="button"
                      className="chip wf-var-chip mono"
                      disabled={disabled}
                      onClick={() => insertVariable(token)}
                    >
                      {token}
                    </button>
                  ))}
                </div>
              </div>

              <div className="field-group">
                <label
                  className="field-label"
                  htmlFor={`${idPrefix}-step-prompt`}
                >
                  Prompt cho Agent *
                </label>
                <textarea
                  ref={promptRef}
                  id={`${idPrefix}-step-prompt`}
                  className="text-area"
                  rows={4}
                  placeholder="Nhập prompt... có thể dùng {{title}}, {{description}}, {{prev_output}}, {{checkpoint_note}}"
                  value={activeStep.prompt ?? ""}
                  disabled={disabled}
                  onChange={(e) => patchActiveStep({ prompt: e.target.value })}
                />
              </div>
            </>
          ) : (
            <p className="setting-hint">
              Bước Checkpoint sẽ tạm dừng workflow tại đây để bạn duyệt kết quả,
              nhập ghi chú hoặc chọn chạy lại bước trước.
            </p>
          )}
        </div>
      )}
    </div>
  );
}

export interface WorkflowTemplateSheetProps {
  open: boolean;
  initialTemplate: WorkflowTemplate | null;
  initialSteps?: WorkflowStepSpec[] | null;
  initialName?: string;
  projects: Project[];
  sessions: Session[];
  availableModels: AgentModelInfo[];
  defaultModelId: string | null;
  onSaved: (saved: WorkflowTemplate) => Promise<void>;
  onClose: () => void;
}

export function WorkflowTemplateSheet({
  open,
  initialTemplate,
  initialSteps = null,
  initialName = "",
  projects,
  sessions,
  availableModels,
  defaultModelId,
  onSaved,
  onClose,
}: WorkflowTemplateSheetProps) {
  const [name, setName] = useState("");
  const [description, setDescription] = useState("");
  const [defaultProjectName, setDefaultProjectName] = useState("");
  const [autoApprove, setAutoApprove] = useState(false);
  const [steps, setSteps] = useState<WorkflowStepSpec[]>(() => [
    makeDefaultStepSpec("agent_prompt"),
  ]);
  const [activeStepIndex, setActiveStepIndex] = useState(0);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const wasOpenRef = useRef(false);
  const composingRef = useRef(false);

  const projectOptions = useMemo(
    () => collectWorkflowProjectOptions(projects, sessions),
    [projects, sessions]
  );

  useEffect(() => {
    const wasOpen = wasOpenRef.current;
    wasOpenRef.current = open;
    if (open && !wasOpen) {
      setError(null);
      setSubmitting(false);
      composingRef.current = false;
      if (initialTemplate) {
        setName(initialTemplate.name);
        setDescription(initialTemplate.description ?? "");
        setDefaultProjectName(initialTemplate.defaultProjectName ?? "");
        setAutoApprove(Boolean(initialTemplate.autoApprove));
        setSteps(sanitizeStepsForTemplate(initialTemplate.steps));
        setActiveStepIndex(0);
      } else {
        setName(initialName);
        setDescription("");
        setDefaultProjectName("");
        setAutoApprove(false);
        setSteps(
          initialSteps && initialSteps.length > 0
            ? sanitizeStepsForTemplate(initialSteps)
            : [makeDefaultStepSpec("agent_prompt")]
        );
        setActiveStepIndex(0);
      }
    }
  }, [open, initialTemplate, initialSteps, initialName]);

  if (!open) return null;

  const isEditing = Boolean(initialTemplate?.id);
  const nameCharCount = countUnicodeChars(name.trim());
  const nameTooLong = nameCharCount > MAX_WORKFLOW_NAME_CHARS;

  const handleNameKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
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

    const built = buildWorkflowTemplateInput({
      name,
      description,
      defaultProjectName,
      autoApprove,
      steps,
    });
    if (built.error || !built.input) {
      setError(built.error ?? "Dữ liệu template không hợp lệ.");
      return;
    }

    setSubmitting(true);
    setError(null);
    try {
      const saved =
        isEditing && initialTemplate
          ? await updateWorkflowTemplate(initialTemplate.id, built.input)
          : await createWorkflowTemplate(built.input);
      await onSaved(saved);
      onClose();
    } catch (err) {
      setError(formatApiError(err, "Không thể lưu Workflow Template."));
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
      <div
        className="sheet sheet--tall"
        role="dialog"
        aria-label={
          isEditing ? "Sửa Workflow Template" : "Tạo Workflow Template"
        }
      >
        <div className="sheet-handle" />
        <div className="sheet-header">
          <h3 className="sheet-title">
            {isEditing ? "Sửa Workflow Template" : "Tạo Workflow Template"}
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

        <form className="sheet-body" onSubmit={(e) => void handleSubmit(e)}>
          {error && (
            <div className="banner banner--error" style={{ margin: 0 }} role="alert">
              <span>{error}</span>
            </div>
          )}

          <div className="field-group">
            <div className="action-section-head">
              <label className="field-label" htmlFor="wf-tpl-name">
                Tên Template *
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
              id="wf-tpl-name"
              type="text"
              className="text-input"
              placeholder="Ví dụ: Code → Review phiên mới → Duyệt"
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
              onKeyDown={handleNameKeyDown}
              onChange={(e) => setName(e.target.value)}
            />
          </div>

          <div className="field-group">
            <label className="field-label" htmlFor="wf-tpl-desc">
              Mô tả (tùy chọn)
            </label>
            <input
              id="wf-tpl-desc"
              type="text"
              className="text-input"
              placeholder="Mô tả ngắn gọn mục đích của quy trình..."
              value={description}
              disabled={submitting}
              onKeyDown={guardImeEnterKeyDown}
              onChange={(e) => setDescription(e.target.value)}
            />
          </div>

          <div className="field-group">
            <span className="field-label">Dự án mặc định</span>
            <div className="chip-row">
              <button
                type="button"
                className={`chip ${
                  defaultProjectName.trim() === "" ? "chip--active" : ""
                }`}
                disabled={submitting}
                onClick={() => setDefaultProjectName("")}
              >
                Không cố định
              </button>
              {projectOptions.map((opt) => {
                const picked =
                  normalizeProjectKey(defaultProjectName) ===
                  normalizeProjectKey(opt.projectName);
                return (
                  <button
                    key={opt.workspacePath}
                    type="button"
                    className={`chip ${picked ? "chip--active" : ""}`}
                    disabled={submitting}
                    onClick={() => setDefaultProjectName(opt.projectName)}
                  >
                    {opt.projectName}
                  </button>
                );
              })}
            </div>
          </div>

          <div className="setting-card">
            <div className="option-main">
              <span className="option-name">Tự duyệt mặc định (Auto-Approve)</span>
              <span className="option-desc">
                Tự động duyệt các yêu cầu quyền của agent khi chạy template này.
              </span>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={autoApprove}
              aria-label="Tự duyệt mặc định"
              className={`toggle-switch ${
                autoApprove ? "toggle-switch--on" : ""
              }`}
              disabled={submitting}
              onClick={() => setAutoApprove((prev) => !prev)}
            >
              <span className="toggle-knob" />
            </button>
          </div>

          <WorkflowStepEditor
            steps={steps}
            activeStepIndex={activeStepIndex}
            onSelectStep={setActiveStepIndex}
            onChangeSteps={(next, nextIdx) => {
              setSteps(next);
              if (nextIdx !== undefined) setActiveStepIndex(nextIdx);
            }}
            availableModels={availableModels}
            defaultModelId={defaultModelId}
            disabled={submitting}
            idPrefix="wf-tpl"
          />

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
              {submitting
                ? "Đang lưu..."
                : isEditing
                  ? "Lưu thay đổi"
                  : "Tạo Template"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
