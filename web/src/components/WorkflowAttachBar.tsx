import { useEffect, useMemo, useState } from "react";
import {
  collectWorkflowTargetSessions,
  createAttachedDraftFromTemplate,
  createCustomAttachedDraft,
  createExistingSessionAttachedDraft,
  formatAttachedWorkflowPreviewSteps,
  pickHandoffTargetSession,
  validateAttachedWorkflowDraft,
  validateWorkflowSteps,
  type WorkflowAttachDraft,
} from "../lib/workflows";
import {
  sessionDisplayTitle,
  type AgentModelInfo,
  type Project,
  type ServerStreamingTurn,
  type Session,
  type WorkflowRun,
  type WorkflowStepSpec,
  type WorkflowTemplate,
} from "../types";
import {
  WorkflowStepEditor,
  WorkflowTemplateSheet,
} from "./WorkflowTemplateSheet";

export interface WorkflowAttachTriggerProps {
  attached: boolean;
  stepCount?: number;
  open: boolean;
  disabled: boolean;
  title?: string;
  onClick: () => void;
}

export function WorkflowAttachTrigger({
  attached,
  stepCount = 0,
  open,
  disabled,
  title,
  onClick,
}: WorkflowAttachTriggerProps) {
  return (
    <button
      type="button"
      className={`composer-pill ${attached ? "composer-pill--active" : ""}`}
      disabled={disabled}
      title={title}
      aria-expanded={open}
      aria-pressed={attached}
      onClick={onClick}
    >
      <span>
        ＋ Chain steps{attached && stepCount > 0 ? ` (${stepCount})` : ""}
      </span>
    </button>
  );
}

export interface WorkflowAttachBarProps {
  draft: WorkflowAttachDraft | null;
  templates: WorkflowTemplate[];
  sessions: Session[];
  runs: WorkflowRun[];
  currentSession: Session;
  disabled: boolean;
  onChange: (next: WorkflowAttachDraft | null) => void;
  prompt?: string;
  streamingTurns?: Readonly<Record<string, ServerStreamingTurn>>;
  availableModels?: AgentModelInfo[];
  defaultModelId?: string | null;
  projects?: Project[];
  onTemplateSaved?: (saved: WorkflowTemplate) => Promise<void>;
  menuOpen?: boolean;
  onMenuOpenChange?: (open: boolean) => void;
  error?: string | null;
  onClearError?: () => void;
  /** Number of ready composer attachments merged into the run (Stage 2E-2). */
  composerAttachmentCount?: number;
}

function cloneStepSpecs(steps: readonly WorkflowStepSpec[]): WorkflowStepSpec[] {
  return steps.map((step) => ({
    ...step,
    ...(step.attachments
      ? { attachments: step.attachments.map((att) => ({ ...att })) }
      : {}),
  }));
}

export function WorkflowAttachBar({
  draft,
  templates,
  sessions,
  runs,
  currentSession,
  disabled,
  onChange,
  prompt = "",
  streamingTurns,
  availableModels = [],
  defaultModelId = null,
  projects = [],
  onTemplateSaved,
  menuOpen,
  onMenuOpenChange,
  error = null,
  onClearError,
  composerAttachmentCount = 0,
}: WorkflowAttachBarProps) {
  const [internalMenuOpen, setInternalMenuOpen] = useState(false);
  const [editorDraft, setEditorDraft] = useState<WorkflowAttachDraft | null>(
    null
  );
  const [editorSteps, setEditorSteps] = useState<WorkflowStepSpec[]>([]);
  const [editorActiveStepIdx, setEditorActiveStepIdx] = useState(0);
  const [editorError, setEditorError] = useState<string | null>(null);
  const [saveTemplateOpen, setSaveTemplateOpen] = useState(false);

  const isControlledMenu = menuOpen !== undefined;
  const effectiveMenuOpen =
    (isControlledMenu ? menuOpen : internalMenuOpen) && !disabled;

  const setMenuOpen = (next: boolean) => {
    if (isControlledMenu) {
      onMenuOpenChange?.(next);
    } else {
      setInternalMenuOpen(next);
    }
  };

  useEffect(() => {
    if (disabled) {
      if (isControlledMenu) {
        onMenuOpenChange?.(false);
      } else {
        setInternalMenuOpen(false);
      }
    }
  }, [disabled, isControlledMenu, onMenuOpenChange]);

  useEffect(() => {
    if (!effectiveMenuOpen) return;
    const handleKeyDown = (e: globalThis.KeyboardEvent) => {
      if (e.key === "Escape") {
        if (isControlledMenu) {
          onMenuOpenChange?.(false);
        } else {
          setInternalMenuOpen(false);
        }
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [effectiveMenuOpen, isControlledMenu, onMenuOpenChange]);

  const targetSessions = useMemo(
    () =>
      collectWorkflowTargetSessions(sessions, runs, {
        workspacePath: currentSession.workspacePath,
        streamingTurns,
        excludeSessionId: currentSession.id,
      }),
    [
      sessions,
      runs,
      currentSession.id,
      currentSession.workspacePath,
      streamingTurns,
    ]
  );

  const firstSelectableTarget = useMemo(
    () => pickHandoffTargetSession(targetSessions, currentSession.id),
    [targetSessions, currentSession.id]
  );

  const previewSteps = useMemo(
    () =>
      draft
        ? formatAttachedWorkflowPreviewSteps(
            draft,
            prompt,
            composerAttachmentCount > 0
          )
        : [],
    [draft, prompt, composerAttachmentCount]
  );

  const draftValidationError = useMemo(
    () => (draft ? validateAttachedWorkflowDraft(draft) : null),
    [draft]
  );

  const displayedError = error ?? draftValidationError;

  const openStepEditor = (sourceDraft: WorkflowAttachDraft) => {
    setMenuOpen(false);
    setEditorDraft({
      ...sourceDraft,
      steps: cloneStepSpecs(sourceDraft.steps),
    });
    setEditorSteps(cloneStepSpecs(sourceDraft.steps));
    setEditorActiveStepIdx(0);
    setEditorError(null);
  };

  const closeStepEditor = () => {
    setEditorDraft(null);
    setEditorError(null);
  };

  const handleSaveStepEditor = () => {
    if (!editorDraft) return;
    const err = validateWorkflowSteps(editorSteps, false);
    if (err) {
      setEditorError(err);
      return;
    }
    onChange({
      ...editorDraft,
      steps: cloneStepSpecs(editorSteps),
    });
    setEditorDraft(null);
    setEditorError(null);
  };

  const handlePickTemplate = (tpl: WorkflowTemplate) => {
    onChange(createAttachedDraftFromTemplate(tpl));
    setMenuOpen(false);
  };

  return (
    <div className="wf-attach-root">
      {!isControlledMenu && (
        <div className="wf-attach-standalone-trigger">
          <WorkflowAttachTrigger
            attached={draft !== null}
            stepCount={draft?.steps.length ?? 0}
            open={effectiveMenuOpen}
            disabled={disabled}
            onClick={() => setMenuOpen(!effectiveMenuOpen)}
          />
        </div>
      )}

      {effectiveMenuOpen && (
        <>
          <div
            className="wf-attach-backdrop"
            aria-hidden="true"
            onClick={() => setMenuOpen(false)}
          />
          <div
            className="wf-attach-popover"
            role="dialog"
            aria-label="Gắn chuỗi Workflow"
          >
            <div className="wf-attach-popover-head">
              <span className="wf-attach-popover-title">
                Gắn chuỗi Workflow
              </span>
              <button
                type="button"
                className="icon-btn wf-attach-popover-close"
                aria-label="Đóng menu chuỗi"
                onClick={() => setMenuOpen(false)}
              >
                ×
              </button>
            </div>

            <div className="wf-attach-popover-section">
              <button
                type="button"
                className="wf-attach-menu-item"
                onClick={() => openStepEditor(createCustomAttachedDraft())}
              >
                <div className="wf-attach-menu-main">
                  <span className="wf-attach-menu-name">
                    Custom follow-up steps
                  </span>
                  <span className="wf-attach-menu-desc">
                    Tạo nhanh các bước nối tiếp và chỉnh sửa ngay
                  </span>
                </div>
                <span className="wf-attach-menu-arrow">Mở →</span>
              </button>

              {firstSelectableTarget && (
                <button
                  type="button"
                  className="wf-attach-menu-item"
                  onClick={() =>
                    openStepEditor(
                      createExistingSessionAttachedDraft(
                        firstSelectableTarget.session
                      )
                    )
                  }
                >
                  <div className="wf-attach-menu-main">
                    <span className="wf-attach-menu-name">
                      Hand off to existing session
                    </span>
                    <span className="wf-attach-menu-desc">
                      Chuyển sang “
                      {sessionDisplayTitle(firstSelectableTarget.session)}” ·{" "}
                      {firstSelectableTarget.statusHint}
                    </span>
                  </div>
                  <span className="wf-attach-menu-arrow">Mở →</span>
                </button>
              )}
            </div>

            <div className="wf-attach-popover-templates">
              <div className="wf-attach-popover-label">Template đã lưu</div>
              {templates.length === 0 ? (
                <div className="wf-attach-empty">
                  Chưa có Template — dùng Custom follow-up steps hoặc tạo
                  Template trong Workflows.
                </div>
              ) : (
                <div className="wf-attach-template-list">
                  {templates.map((tpl) => {
                    const isPicked =
                      draft?.source === "template" &&
                      draft.templateId === tpl.id;
                    return (
                      <button
                        key={tpl.id}
                        type="button"
                        className={`wf-attach-template-item ${
                          isPicked ? "wf-attach-template-item--active" : ""
                        }`}
                        onClick={() => handlePickTemplate(tpl)}
                      >
                        <div className="wf-attach-menu-main">
                          <span className="wf-attach-menu-name">
                            {tpl.name}
                          </span>
                          <span className="wf-attach-menu-desc">
                            {tpl.steps.length} bước
                            {tpl.description?.trim()
                              ? ` · ${tpl.description.trim()}`
                              : ""}
                          </span>
                        </div>
                        <span className="wf-attach-menu-arrow">
                          {isPicked ? "✓" : "Gắn"}
                        </span>
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
          </div>
        </>
      )}

      {draft && (
        <div
          className="wf-attach-chip"
          role="region"
          aria-label="Chuỗi workflow đã gắn"
        >
          <div className="wf-attach-chip-head">
            <div className="wf-attach-chip-title-group">
              <span className="wf-attach-badge">⛓ Workflow</span>
              <span className="wf-attach-chip-title">
                {draft.templateName?.trim() || "Chuỗi bước tùy chỉnh"}
              </span>
              <span className="wf-attach-chip-count">
                {draft.steps.length} bước
              </span>
            </div>
            <button
              type="button"
              className="wf-attach-chip-remove"
              aria-label="Gỡ chuỗi workflow"
              disabled={disabled}
              onClick={() => onChange(null)}
            >
              ×
            </button>
          </div>

          {displayedError && (
            <div className="wf-attach-chip-error" role="alert">
              <span>{displayedError}</span>
              {error && onClearError && (
                <button
                  type="button"
                  className="banner-dismiss"
                  aria-label="Đóng lỗi"
                  onClick={onClearError}
                >
                  ×
                </button>
              )}
            </div>
          )}

          {composerAttachmentCount > 0 && draft && (
            <div className="wf-attach-chip-att-summary">
              {draft.combineMode === "append"
                ? `${composerAttachmentCount} tệp từ Composer sẽ gửi ở Bước 0`
                : `${composerAttachmentCount} tệp từ Composer sẽ gộp vào bước AI đầu tiên`}
            </div>
          )}

          {previewSteps.length > 0 && (
            <div className="wf-attach-chip-preview">
              {previewSteps.join(" → ")}
            </div>
          )}

          <div className="wf-attach-chip-controls">
            <div
              className="wf-attach-mode-group"
              role="group"
              aria-label="Cách ghép prompt với chuỗi"
            >
              <button
                type="button"
                className={`wf-mode-pill ${
                  draft.combineMode === "append" ? "wf-mode-pill--active" : ""
                }`}
                aria-pressed={draft.combineMode === "append"}
                disabled={disabled}
                onClick={() =>
                  onChange({ ...draft, combineMode: "append" })
                }
              >
                Nối sau prompt
              </button>
              <button
                type="button"
                className={`wf-mode-pill ${
                  draft.combineMode === "template_vars"
                    ? "wf-mode-pill--active"
                    : ""
                }`}
                aria-pressed={draft.combineMode === "template_vars"}
                disabled={disabled}
                onClick={() =>
                  onChange({ ...draft, combineMode: "template_vars" })
                }
              >
                Dùng prompt làm biến
              </button>
            </div>

            <div className="wf-attach-chip-actions">
              <button
                type="button"
                className="btn btn--sm"
                disabled={disabled}
                onClick={() => openStepEditor(draft)}
              >
                Sửa bước
              </button>
              <button
                type="button"
                className="btn btn--sm"
                disabled={disabled || draft.steps.length === 0}
                onClick={() => setSaveTemplateOpen(true)}
              >
                Lưu thành template
              </button>
            </div>
          </div>
        </div>
      )}

      {editorDraft && (
        <div
          className="sheet-backdrop"
          onClick={(e) => {
            if (e.target === e.currentTarget) closeStepEditor();
          }}
        >
          <div
            className="sheet sheet--tall"
            role="dialog"
            aria-label="Chỉnh sửa chuỗi bước"
          >
            <div className="sheet-handle" />
            <div className="sheet-header">
              <h3 className="sheet-title">Chỉnh sửa chuỗi bước</h3>
              <button
                type="button"
                className="icon-btn"
                aria-label="Đóng"
                onClick={closeStepEditor}
              >
                ×
              </button>
            </div>

            <div className="sheet-body">
              {editorError && (
                <div
                  className="banner banner--error"
                  style={{ margin: 0 }}
                  role="alert"
                >
                  <span>{editorError}</span>
                </div>
              )}

              <WorkflowStepEditor
                steps={editorSteps}
                activeStepIndex={editorActiveStepIdx}
                onSelectStep={setEditorActiveStepIdx}
                onChangeSteps={(next, nextIdx) => {
                  setEditorSteps(next);
                  if (nextIdx !== undefined) {
                    setEditorActiveStepIdx(nextIdx);
                  }
                  setEditorError(null);
                }}
                availableModels={availableModels}
                defaultModelId={defaultModelId}
                disabled={disabled}
                idPrefix="wf-attach"
                allowExistingSession={true}
                targetSessions={targetSessions}
                attachmentMode="full"
                workspacePath={currentSession.workspacePath}
              />

              <div className="action-btn-row">
                <button
                  type="button"
                  className="btn"
                  onClick={closeStepEditor}
                >
                  Huỷ
                </button>
                <button
                  type="button"
                  className="btn btn--primary"
                  disabled={disabled}
                  onClick={handleSaveStepEditor}
                >
                  Lưu
                </button>
              </div>
            </div>
          </div>
        </div>
      )}

      <WorkflowTemplateSheet
        open={saveTemplateOpen}
        initialTemplate={null}
        initialSteps={draft?.steps ?? null}
        initialName={draft?.templateName ?? ""}
        projects={projects}
        sessions={sessions}
        availableModels={availableModels}
        defaultModelId={defaultModelId}
        onSaved={async (saved) => {
          if (onTemplateSaved) {
            await onTemplateSaved(saved);
          }
        }}
        onClose={() => setSaveTemplateOpen(false)}
      />
    </div>
  );
}
