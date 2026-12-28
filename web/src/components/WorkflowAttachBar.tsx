import { useEffect, useMemo, useRef, useState } from "react";
import {
  collectWorkflowTargetSessions,
  createAttachedDraftFromTemplate,
  createCustomAttachedDraft,
  createExistingSessionAttachedDraft,
  filterWorkflowTemplatesByQuery,
  filterWorkflowTemplatesForProject,
  formatAttachedWorkflowNumberedPreview,
  formatAttachedWorkflowPreviewSteps,
  formatWorkflowStepSummary,
  pickHandoffTargetSession,
  shouldShowAttachCombineToggle,
  validateAttachedWorkflowDraft,
  validateWorkflowSteps,
  WORKFLOW_ATTACH_SEARCH_MIN_TEMPLATES,
  WORKFLOW_STARTER_PRESETS,
  type WorkflowAttachDraft,
  type WorkflowStarterPreset,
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
  sessionStatus?: Session["status"];
  onQuickQueueNow?: (overrideDraft?: WorkflowAttachDraft) => void;
  quickQueueDisabled?: boolean;
  forceOpenEditorSeq?: number;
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
  sessionStatus,
  onQuickQueueNow,
  quickQueueDisabled = false,
  forceOpenEditorSeq = 0,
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
  const [templateQuery, setTemplateQuery] = useState("");
  const [editorDraft, setEditorDraft] = useState<WorkflowAttachDraft | null>(
    null
  );
  const [editorSteps, setEditorSteps] = useState<WorkflowStepSpec[]>([]);
  const [editorActiveStepIdx, setEditorActiveStepIdx] = useState(0);
  const [editorError, setEditorError] = useState<string | null>(null);
  const [saveTemplateOpen, setSaveTemplateOpen] = useState(false);
  const [saveTemplateSteps, setSaveTemplateSteps] = useState<
    WorkflowStepSpec[] | null
  >(null);
  const [saveTemplateName, setSaveTemplateName] = useState("");
  const prevForceEditorSeqRef = useRef(forceOpenEditorSeq);

  const isControlledMenu = menuOpen !== undefined;
  const effectiveMenuOpen =
    (isControlledMenu ? menuOpen : internalMenuOpen) && !disabled;

  const setMenuOpen = (next: boolean) => {
    if (!next) {
      setTemplateQuery("");
    }
    if (isControlledMenu) {
      onMenuOpenChange?.(next);
    } else {
      setInternalMenuOpen(next);
    }
  };

  useEffect(() => {
    if (disabled) {
      setTemplateQuery("");
      if (isControlledMenu) {
        onMenuOpenChange?.(false);
      } else {
        setInternalMenuOpen(false);
      }
    }
  }, [disabled, isControlledMenu, onMenuOpenChange]);

  // Reset picker search query when switching sessions.
  useEffect(() => {
    setTemplateQuery("");
  }, [currentSession.id]);

  useEffect(() => {
    if (
      forceOpenEditorSeq > 0 &&
      forceOpenEditorSeq !== prevForceEditorSeqRef.current &&
      draft
    ) {
      setMenuOpen(false);
      setEditorDraft({
        ...draft,
        steps: cloneStepSpecs(draft.steps),
      });
      setEditorSteps(cloneStepSpecs(draft.steps));
      setEditorActiveStepIdx(0);
      setEditorError(null);
    }
    prevForceEditorSeqRef.current = forceOpenEditorSeq;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [forceOpenEditorSeq, draft]);

  useEffect(() => {
    if (!effectiveMenuOpen && !editorDraft) return;
    const handleKeyDown = (e: globalThis.KeyboardEvent) => {
      if (e.key !== "Escape") return;
      if (saveTemplateOpen) return;
      if (effectiveMenuOpen) {
        setMenuOpen(false);
      } else if (editorDraft) {
        setEditorDraft(null);
        setEditorError(null);
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [effectiveMenuOpen, editorDraft, saveTemplateOpen]);

  const projectTemplates = useMemo(
    () =>
      filterWorkflowTemplatesForProject(templates, {
        projectName: currentSession.projectName,
        workspacePath: currentSession.workspacePath,
      }),
    [templates, currentSession.projectName, currentSession.workspacePath]
  );

  const hasSavedTemplates = projectTemplates.length > 0;
  const showTemplateSearch =
    projectTemplates.length >= WORKFLOW_ATTACH_SEARCH_MIN_TEMPLATES;

  const filteredSavedTemplates = useMemo(
    () => filterWorkflowTemplatesByQuery(projectTemplates, templateQuery),
    [projectTemplates, templateQuery]
  );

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

  const numberedPreviewLine = useMemo(
    () =>
      draft
        ? formatAttachedWorkflowNumberedPreview(
            draft,
            prompt,
            composerAttachmentCount > 0
          )
        : "",
    [draft, prompt, composerAttachmentCount]
  );

  const editorPreviewCount = useMemo(() => {
    if (!editorDraft) return 0;
    return formatAttachedWorkflowPreviewSteps(
      { ...editorDraft, steps: editorSteps },
      prompt,
      composerAttachmentCount > 0
    ).length;
  }, [editorDraft, editorSteps, prompt, composerAttachmentCount]);

  const draftValidationError = useMemo(
    () => (draft ? validateAttachedWorkflowDraft(draft) : null),
    [draft]
  );

  const displayedError = error ?? draftValidationError;
  const trimmedPrompt = prompt.trim();
  const isSessionBusy =
    sessionStatus === "running" || sessionStatus === "waiting_permission";
  const showQuickQueue =
    Boolean(draft) && trimmedPrompt === "" && Boolean(onQuickQueueNow);
  const showEditorQuickQueue =
    Boolean(editorDraft) && trimmedPrompt === "" && Boolean(onQuickQueueNow);
  const showCombineToggle = shouldShowAttachCombineToggle(draft, prompt);
  const showEditorCombineToggle = shouldShowAttachCombineToggle(
    editorDraft,
    prompt
  );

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

  const commitStepEditor = (): WorkflowAttachDraft | null => {
    if (!editorDraft) return null;
    const err = validateWorkflowSteps(editorSteps, false);
    if (err) {
      setEditorError(err);
      return null;
    }
    const committed: WorkflowAttachDraft = {
      ...editorDraft,
      steps: cloneStepSpecs(editorSteps),
    };
    onChange(committed);
    setEditorDraft(null);
    setEditorError(null);
    return committed;
  };

  const handleSaveStepEditor = () => {
    commitStepEditor();
  };

  const handleQuickRunFromEditor = () => {
    const committed = commitStepEditor();
    if (!committed) return;
    onQuickQueueNow?.(committed);
  };

  const handleOpenSaveTemplate = (
    steps: readonly WorkflowStepSpec[],
    name: string
  ) => {
    setSaveTemplateSteps(cloneStepSpecs(steps));
    setSaveTemplateName(name);
    setSaveTemplateOpen(true);
  };

  const handlePickTemplateOrPreset = (
    source: WorkflowTemplate | WorkflowStarterPreset
  ) => {
    onChange(createAttachedDraftFromTemplate(source));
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
            onClick={() => {
              if (draft) {
                openStepEditor(draft);
              } else {
                setMenuOpen(!effectiveMenuOpen);
              }
            }}
          />
        </div>
      )}

      {effectiveMenuOpen && (
        <div
          className="wf-attach-popover-backdrop"
          role="presentation"
          onClick={(e) => {
            if (e.target === e.currentTarget) {
              setMenuOpen(false);
            }
          }}
        >
          <div
            className="wf-attach-popover"
            role="dialog"
            aria-label="Chain next steps"
          >
            <div className="wf-attach-popover-head">
              <div className="wf-attach-popover-copy">
                <div className="wf-attach-popover-title">
                  <span className="wf-attach-badge">⛓</span>
                  <span>Chain next steps</span>
                </div>
                <p className="wf-attach-popover-sub">
                  Build custom follow-up steps or quickly pick a saved template.
                </p>
              </div>
              <button
                type="button"
                className="icon-btn wf-attach-popover-close"
                aria-label="Close"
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
                <span className="wf-attach-action-icon">+</span>
                <div className="wf-attach-menu-main">
                  <span className="wf-attach-menu-name">
                    Custom follow-up steps
                  </span>
                  <span className="wf-attach-menu-desc">
                    Continue on this session or open a new session
                  </span>
                </div>
                <span className="wf-attach-menu-arrow">→</span>
              </button>

              {firstSelectableTarget && (
                <button
                  type="button"
                  className="wf-attach-menu-item wf-attach-menu-item--handoff"
                  onClick={() =>
                    openStepEditor(
                      createExistingSessionAttachedDraft(
                        firstSelectableTarget.session
                      )
                    )
                  }
                >
                  <span className="wf-attach-action-icon wf-attach-action-icon--handoff">
                    →
                  </span>
                  <div className="wf-attach-menu-main">
                    <span className="wf-attach-menu-name">
                      Hand off to existing session
                    </span>
                    <span className="wf-attach-menu-desc">
                      Continue in “
                      {sessionDisplayTitle(firstSelectableTarget.session)}” ·{" "}
                      {firstSelectableTarget.statusHint}
                    </span>
                  </div>
                  <span className="wf-attach-menu-arrow">→</span>
                </button>
              )}
            </div>

            <div className="wf-attach-popover-templates">
              <div className="wf-attach-popover-section-bar">
                <div className="wf-attach-popover-label">
                  {hasSavedTemplates
                    ? `Saved templates (${projectTemplates.length})`
                    : "Starter presets"}
                </div>
                {hasSavedTemplates && showTemplateSearch && (
                  <input
                    type="search"
                    className="wf-attach-popover-search"
                    placeholder="Search workflow templates..."
                    aria-label="Search workflow templates"
                    value={templateQuery}
                    onChange={(e) => setTemplateQuery(e.target.value)}
                  />
                )}
              </div>

              <div className="wf-attach-template-list">
                {hasSavedTemplates ? (
                  filteredSavedTemplates.length > 0 ? (
                    filteredSavedTemplates.map((tpl) => {
                      const isPicked =
                        draft?.source === "template" &&
                        draft.templateId === tpl.id;
                      const tplProj = (tpl.defaultProjectName ?? "").trim();
                      const stepSummary = formatWorkflowStepSummary(tpl.steps);
                      return (
                        <button
                          key={tpl.id}
                          type="button"
                          className={`wf-attach-template-item ${
                            isPicked ? "wf-attach-template-item--active" : ""
                          }`}
                          onClick={() => handlePickTemplateOrPreset(tpl)}
                        >
                          <div className="wf-attach-menu-main">
                            <span className="wf-attach-template-head">
                              <span className="wf-attach-menu-name">
                                {tpl.name}
                              </span>
                              {tplProj && (
                                <span className="wf-attach-template-proj">
                                  {tplProj}
                                </span>
                              )}
                            </span>
                            <span className="wf-attach-menu-desc">
                              {tpl.steps.length}{" "}
                              {tpl.steps.length === 1 ? "step" : "steps"}
                              {stepSummary ? ` · ${stepSummary}` : ""}
                            </span>
                          </div>
                          {isPicked && (
                            <span className="wf-attach-menu-arrow">✓</span>
                          )}
                        </button>
                      );
                    })
                  ) : (
                    <div className="wf-attach-empty">
                      No matching workflow templates found
                    </div>
                  )
                ) : (
                  WORKFLOW_STARTER_PRESETS.map((preset) => (
                    <button
                      key={preset.key}
                      type="button"
                      className="wf-attach-template-item"
                      onClick={() => handlePickTemplateOrPreset(preset)}
                    >
                      <div className="wf-attach-menu-main">
                        <span className="wf-attach-menu-name">
                          {preset.name} (Preset)
                        </span>
                        <span className="wf-attach-menu-desc">
                          {preset.steps.length}{" "}
                          {preset.steps.length === 1 ? "step" : "steps"} ·{" "}
                          {formatWorkflowStepSummary(preset.steps)}
                        </span>
                      </div>
                    </button>
                  ))
                )}
              </div>
            </div>
          </div>
        </div>
      )}

      {draft && (
        <div
          className="wf-attach-chip"
          role="region"
          aria-label="Attached workflow chain"
        >
          <div className="wf-attach-chip-head">
            <div className="wf-attach-chip-title-group">
              <span className="wf-attach-badge">⛓ Workflow</span>
              <span className="wf-attach-chip-title">
                {draft.templateName?.trim() || "Next steps"}
              </span>
              <span className="wf-attach-chip-count">
                {previewSteps.length}{" "}
                {previewSteps.length === 1 ? "step" : "steps"}
              </span>
            </div>

            <div className="wf-attach-chip-actions">
              {showQuickQueue && (
                <button
                  type="button"
                  className="btn btn--sm btn--primary"
                  disabled={disabled || quickQueueDisabled}
                  onClick={() => onQuickQueueNow?.()}
                >
                  ▶ {isSessionBusy ? "Queue now" : "Run now"}
                </button>
              )}
              <button
                type="button"
                className="btn btn--sm"
                disabled={disabled}
                onClick={() => openStepEditor(draft)}
              >
                Edit steps
              </button>
              <button
                type="button"
                className="wf-attach-chip-remove"
                aria-label="Remove workflow chain"
                disabled={disabled}
                onClick={() => onChange(null)}
              >
                ×
              </button>
            </div>
          </div>

          {numberedPreviewLine && (
            <div
              className="wf-attach-chip-preview"
              title={numberedPreviewLine}
            >
              {numberedPreviewLine}
            </div>
          )}

          {composerAttachmentCount > 0 && (
            <div className="wf-attach-chip-att-summary">
              {draft.combineMode === "append"
                ? `${composerAttachmentCount} file(s) from Composer will be sent in Step 0`
                : `${composerAttachmentCount} file(s) from Composer will be merged into the first AI step`}
            </div>
          )}

          {showCombineToggle && (
            <div
              className="wf-attach-mode-group"
              role="group"
              aria-label="How to combine prompt with template"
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
                Append after request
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
                Fill into template
              </button>
            </div>
          )}

          {displayedError && (
            <div className="wf-attach-chip-error" role="alert">
              <span>{displayedError}</span>
              {error && onClearError && (
                <button
                  type="button"
                  className="banner-dismiss"
                  aria-label="Dismiss error"
                  onClick={onClearError}
                >
                  ×
                </button>
              )}
            </div>
          )}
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
            aria-label="Edit follow-up steps"
          >
            <div className="sheet-handle" />
            <div className="sheet-header">
              <div className="wf-attach-chip-title-group">
                <span className="wf-attach-badge">⛓</span>
                <h3 className="sheet-title">
                  {editorDraft.templateName?.trim() || "Chain next steps"}
                </h3>
                <span className="wf-attach-chip-count">
                  {editorPreviewCount}{" "}
                  {editorPreviewCount === 1 ? "step" : "steps"}
                </span>
              </div>
              <button
                type="button"
                className="icon-btn"
                aria-label="Close"
                onClick={closeStepEditor}
              >
                ×
              </button>
            </div>

            <div className="sheet-body">
              {showEditorCombineToggle && (
                <div
                  className="wf-attach-mode-group"
                  role="group"
                  aria-label="How to combine prompt with template"
                >
                  <button
                    type="button"
                    className={`wf-mode-pill ${
                      editorDraft.combineMode === "append"
                        ? "wf-mode-pill--active"
                        : ""
                    }`}
                    aria-pressed={editorDraft.combineMode === "append"}
                    disabled={disabled}
                    onClick={() =>
                      setEditorDraft((prev) =>
                        prev ? { ...prev, combineMode: "append" } : prev
                      )
                    }
                  >
                    Append after request
                  </button>
                  <button
                    type="button"
                    className={`wf-mode-pill ${
                      editorDraft.combineMode === "template_vars"
                        ? "wf-mode-pill--active"
                        : ""
                    }`}
                    aria-pressed={editorDraft.combineMode === "template_vars"}
                    disabled={disabled}
                    onClick={() =>
                      setEditorDraft((prev) =>
                        prev ? { ...prev, combineMode: "template_vars" } : prev
                      )
                    }
                  >
                    Fill into template
                  </button>
                </div>
              )}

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

              <div className="wf-attach-editor-footer">
                <button
                  type="button"
                  className="btn btn--sm"
                  disabled={disabled || editorSteps.length === 0}
                  onClick={() =>
                    handleOpenSaveTemplate(
                      editorSteps,
                      editorDraft.templateName ?? ""
                    )
                  }
                >
                  Save template
                </button>
                <div className="wf-attach-editor-footer-right">
                  <button
                    type="button"
                    className="btn"
                    onClick={closeStepEditor}
                  >
                    Cancel
                  </button>
                  <button
                    type="button"
                    className={`btn ${showEditorQuickQueue ? "" : "btn--primary"}`}
                    disabled={disabled}
                    onClick={handleSaveStepEditor}
                  >
                    Done
                  </button>
                  {showEditorQuickQueue && (
                    <button
                      type="button"
                      className="btn btn--primary"
                      disabled={disabled || quickQueueDisabled}
                      onClick={handleQuickRunFromEditor}
                    >
                      ▶ {isSessionBusy ? "Queue now" : "Run now"}
                    </button>
                  )}
                </div>
              </div>
            </div>
          </div>
        </div>
      )}

      <WorkflowTemplateSheet
        open={saveTemplateOpen}
        initialTemplate={null}
        initialSteps={saveTemplateSteps ?? draft?.steps ?? null}
        initialName={saveTemplateName || draft?.templateName || ""}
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
