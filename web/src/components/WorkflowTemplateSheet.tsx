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
  deleteAttachment,
  formatApiError,
  updateWorkflowTemplate,
  uploadAttachment,
} from "../api";
import {
  appendVariableToken,
  buildWorkflowTemplateInput,
  collectWorkflowProjectOptions,
  getWorkflowStepPreviewTexts,
  makeDefaultStepSpec,
  stripUploadAttachmentsFromSteps,
  WORKFLOW_TEMPLATE_VARIABLES,
  workflowSessionModeLabel,
  workflowStepDisplayTitle,
  workflowStepKindLabel,
  type WorkflowStepAttachmentMode,
  type WorkflowTargetSession,
} from "../lib/workflows";
import {
  COMPOSER_FILE_ACCEPT,
  extractClipboardFiles,
  hasTransferFiles,
  promptAttachmentsEqual,
  promptAttachmentsToComposerItems,
  readyComposerAttachments,
  type ComposerAttachmentItem,
} from "../lib/attachments";
import { useComposerAttachments } from "../lib/useComposerAttachments";
import { useFileMentionPicker } from "../lib/useFileMentionPicker";
import {
  countUnicodeChars,
  MAX_WORKFLOW_NAME_CHARS,
  normalizeProjectKey,
  sessionDisplayTitle,
  type AgentModelInfo,
  type Project,
  type PromptAttachment,
  type Session,
  type WorkflowSessionMode,
  type WorkflowStepKind,
  type WorkflowStepSpec,
  type WorkflowTemplate,
} from "../types";
import { AttachmentStrip } from "./AttachmentStrip";
import { FileMentionPicker } from "./FileMentionPicker";
import { ImageLightboxModal } from "./ImageLightboxModal";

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
  /** Shows the "+ Update Task" button when task-status steps are applicable (Go parity). */
  showTaskStatusOption?: boolean;
  /** Stage 2E-2: attachment capability for agent_prompt steps. */
  attachmentMode?: WorkflowStepAttachmentMode;
  /** Fallback workspace used for `@` mention lookup and upload previews. */
  workspacePath?: string;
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
  showTaskStatusOption = false,
  attachmentMode = "none",
  workspacePath = "",
}: WorkflowStepEditorProps) {
  const [collapsed, setCollapsed] = useState(false);
  const lockedCount = lockedSteps.length;
  const minSteps = minStepsProp ?? (lockedCount > 0 ? 0 : 1);
  const addDisabled =
    disabled || (maxSteps !== undefined && steps.length >= maxSteps);
  const safeActiveIdx =
    activeStepIndex >= 0 && activeStepIndex < steps.length ? activeStepIndex : 0;
  const activeStep = steps[safeActiveIdx];
  const promptRef = useRef<HTMLTextAreaElement | null>(null);
  const stepFileInputRef = useRef<HTMLInputElement | null>(null);

  // -- Stage 2E-2: per-step attachments -------------------------------------
  const [attItems, setAttItems] = useState<ComposerAttachmentItem[]>([]);
  const [attError, setAttError] = useState<string | null>(null);
  const [attNotice, setAttNotice] = useState<string | null>(null);
  const [lightboxImage, setLightboxImage] = useState<{
    src: string;
    name: string;
  } | null>(null);
  const attSyncRef = useRef<{
    idx: number;
    attachments: PromptAttachment[];
  } | null>(null);

  const canAttachStep =
    attachmentMode !== "none" && activeStep?.kind === "agent_prompt";

  // `@` mention resolves against the step's effective workspace: an `existing`
  // target session's workspace wins, otherwise the editor-level workspacePath.
  const effectiveWorkspacePath = useMemo(() => {
    const step = activeStep;
    if (
      step?.kind === "agent_prompt" &&
      (step.sessionMode ?? "continue") === "existing"
    ) {
      const sid = step.targetSessionId?.trim() ?? "";
      if (sid) {
        const found = targetSessions.find(
          (item) => item.session.id === sid
        );
        const ws = found?.session.workspacePath?.trim() ?? "";
        if (ws) return ws;
      }
    }
    return workspacePath.trim();
  }, [activeStep, targetSessions, workspacePath]);

  const stepMention = useFileMentionPicker({
    workspacePath: effectiveWorkspacePath,
    enabled: canAttachStep === true,
    onError: (msg) => setAttError(msg),
  });

  // Close stale mention results when the effective workspace changes.
  useEffect(() => {
    stepMention.dismiss();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [effectiveWorkspacePath]);

  const stepAtt = useComposerAttachments({
    items: attItems,
    onChange: setAttItems,
    uploadAttachment,
    deleteAttachment,
    onError: (msg) => setAttError(msg),
  });

  // External step.attachments -> composer items (only when content changed).
  useEffect(() => {
    if (!canAttachStep || !activeStep) {
      attSyncRef.current = null;
      setAttItems((prev) => (prev.length === 0 ? prev : []));
      return;
    }
    const incoming = (activeStep.attachments ?? []).filter(
      (att) =>
        attachmentMode !== "workspace_only" ||
        (att.kind ?? "").trim().toLowerCase() !== "upload"
    );
    const prev = attSyncRef.current;
    if (
      prev &&
      prev.idx === safeActiveIdx &&
      promptAttachmentsEqual(prev.attachments, incoming)
    ) {
      return;
    }
    attSyncRef.current = { idx: safeActiveIdx, attachments: incoming };
    setAttItems(
      promptAttachmentsToComposerItems(incoming, {
        workspaceOnly: attachmentMode === "workspace_only",
      })
    );
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [
    canAttachStep,
    safeActiveIdx,
    activeStep?.attachments,
    activeStep?.kind,
    attachmentMode,
  ]);

  // Composer items -> step.attachments (only when the ready set changed).
  useEffect(() => {
    if (!canAttachStep || !activeStep) return;
    const ready = readyComposerAttachments(attItems).filter(
      (att) =>
        attachmentMode !== "workspace_only" ||
        (att.kind ?? "").trim().toLowerCase() !== "upload"
    );
    const current = activeStep.attachments ?? [];
    if (promptAttachmentsEqual(ready, current)) return;
    attSyncRef.current = { idx: safeActiveIdx, attachments: ready };
    patchActiveStep({
      attachments: ready.length > 0 ? ready : undefined,
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [attItems, canAttachStep, safeActiveIdx, activeStep?.attachments, attachmentMode]);

  const addStep = (
    kind: WorkflowStepKind,
    sessionMode: WorkflowSessionMode = "continue"
  ) => {
    const next = [...steps, makeDefaultStepSpec(kind, sessionMode)];
    setCollapsed(false);
    onChangeSteps(next, next.length - 1);
  };

  const handleToggleStep = (idx: number) => {
    if (idx === safeActiveIdx && !collapsed) {
      setCollapsed(true);
    } else {
      setCollapsed(false);
      onSelectStep(idx);
    }
  };

  const removeStep = (idx: number) => {
    if (steps.length <= minSteps || idx < 0 || idx >= steps.length) return;
    // Best-effort cleanup of draft uploads referenced only by the removed step.
    const removed = steps[idx];
    if (removed?.kind === "agent_prompt") {
      const stillReferenced = new Set(
        steps
          .filter((_, i) => i !== idx)
          .flatMap((s) => s.attachments ?? [])
          .filter((att) => (att.kind ?? "").trim().toLowerCase() === "upload")
          .map((att) => (att.id ?? "").trim())
      );
      for (const att of removed.attachments ?? []) {
        const id = (att.id ?? "").trim();
        if (
          (att.kind ?? "").trim().toLowerCase() === "upload" &&
          id &&
          !stillReferenced.has(id)
        ) {
          void Promise.resolve(deleteAttachment(id)).catch(() => {});
        }
      }
    }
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

  // -- Stage 2E-2: step attachment interactions ------------------------------
  const syncStepMention = () => {
    const el = promptRef.current;
    if (!el) return;
    stepMention.syncCursor(
      activeStep?.prompt ?? "",
      el.selectionStart ?? (activeStep?.prompt ?? "").length
    );
  };

  const insertStepMentionTrigger = () => {
    if (!activeStep || activeStep.kind !== "agent_prompt") return;
    const el = promptRef.current;
    const current = activeStep.prompt ?? "";
    const pos = el?.selectionStart ?? current.length;
    const nextText = `${current.slice(0, pos)}@${current.slice(pos)}`;
    patchActiveStep({ prompt: nextText });
    window.requestAnimationFrame(() => {
      const ta = promptRef.current;
      if (ta) {
        ta.focus();
        ta.setSelectionRange(pos + 1, pos + 1);
        stepMention.syncCursor(nextText, pos + 1);
      }
    });
  };

  const handleStepPromptKeyDown = (
    e: React.KeyboardEvent<HTMLTextAreaElement>
  ) => {
    if (e.key === "Enter" && (e.nativeEvent.isComposing || e.keyCode === 229)) {
      return;
    }
    if (!stepMention.handleKeyDown(e.key)) return;
    e.preventDefault();
    if (e.key !== "Enter" && e.key !== "Tab") return;
    const current = activeStep?.prompt ?? "";
    const selection = stepMention.confirmSelection(current);
    if (!selection) return;
    stepMention.dismiss();
    stepAtt.addWorkspaceFile(selection.entry);
    patchActiveStep({ prompt: selection.text });
    window.requestAnimationFrame(() => {
      const el = promptRef.current;
      if (el) {
        el.focus();
        el.setSelectionRange(selection.cursor, selection.cursor);
      }
    });
  };

  const handleStepPromptPaste = (e: React.ClipboardEvent) => {
    const files = extractClipboardFiles(e.clipboardData);
    if (files.length === 0) return;
    if (attachmentMode === "workspace_only") {
      e.preventDefault();
      setAttNotice(
        "Templates only support @ workspace files — uploaded files are not attached."
      );
      return;
    }
    if (attachmentMode !== "full") return;
    e.preventDefault();
    setAttNotice(null);
    void stepAtt.addDeviceFiles(files);
  };

  const handleStepDragOver = (e: React.DragEvent) => {
    if (!canAttachStep || !hasTransferFiles(e.dataTransfer)) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = "copy";
  };

  const handleStepDrop = (e: React.DragEvent) => {
    if (!canAttachStep) return;
    const files = Array.from(e.dataTransfer?.files ?? []);
    if (files.length === 0) return;
    e.preventDefault();
    if (attachmentMode === "workspace_only") {
      setAttNotice(
        "Templates only support @ workspace files — uploaded files are not attached."
      );
      return;
    }
    setAttNotice(null);
    void stepAtt.addDeviceFiles(files);
  };

  const handleStepFilesPicked = (fileList: FileList | null) => {
    if (!fileList || fileList.length === 0) return;
    setAttNotice(null);
    void stepAtt.addDeviceFiles(fileList);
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
            <span className="wf-locked-steps-note">Locked</span>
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
            ? `Editable steps (${steps.length})`
            : maxSteps !== undefined
              ? `Steps (${steps.length}/${maxSteps})`
              : `Steps (${steps.length})`}
        </span>
      </div>

      {steps.length === 0 ? (
        <div className="wf-step-empty">
          {emptyHint ??
            "No follow-up steps yet — choose a button below to add a step."}
        </div>
      ) : (
        <div className="wf-step-list" role="list">
          {steps.map((step, idx) => {
            const isExpanded = !collapsed && idx === safeActiveIdx;
            const displayIdx = lockedCount + idx;
            const stepNum = displayIdx + 1;
            const preview = getWorkflowStepPreviewTexts(step);
            const modelBadge =
              step.kind === "agent_prompt" &&
              step.sessionMode !== "existing" &&
              step.model?.trim()
                ? step.model.trim()
                : "";
            return (
              <div
                key={`${idPrefix}-step-${idx}-${step.id ?? "draft"}`}
                className="wf-flow-node"
                role="listitem"
              >
                <div
                  className={`wf-step-card-item ${
                    isExpanded ? "wf-step-card-item--expanded" : ""
                  } ${preview.isIncomplete ? "wf-step-card-item--incomplete" : ""}`}
                >
                  <div className="wf-step-card-head">
                    <button
                      type="button"
                      className="wf-step-summary-btn"
                      aria-expanded={isExpanded}
                      onClick={() => handleToggleStep(idx)}
                    >
                      <span
                        className={`wf-step-num-badge ${
                          isExpanded ? "wf-step-num-badge--active" : ""
                        }`}
                      >
                        {stepNum}
                      </span>
                      <div className="wf-step-summary-main">
                        <div className="wf-step-summary-top">
                          <span className="wf-step-kind-pill">
                            {workflowStepKindLabel(step)}
                          </span>
                          {modelBadge && (
                            <span className="wf-step-model-pill">
                              {modelBadge}
                            </span>
                          )}
                        </div>
                        <span
                          className={`wf-step-summary-title ${
                            preview.isIncomplete ? "is-placeholder" : ""
                          }`}
                        >
                          {preview.primary}
                        </span>
                        {!isExpanded && preview.secondary && (
                          <span className="wf-step-summary-sub">
                            {preview.secondary}
                          </span>
                        )}
                      </div>
                      <span
                        className="wf-step-expand-chevron"
                        aria-hidden="true"
                      >
                        {isExpanded ? "▾" : "▸"}
                      </span>
                    </button>

                    <div className="wf-step-row-controls">
                      <button
                        type="button"
                        className="wf-step-mini-btn"
                        aria-label={`Move step ${stepNum} up`}
                        disabled={disabled || idx === 0}
                        onClick={() => moveStep(idx, -1)}
                      >
                        ↑
                      </button>
                      <button
                        type="button"
                        className="wf-step-mini-btn"
                        aria-label={`Move step ${stepNum} down`}
                        disabled={disabled || idx >= steps.length - 1}
                        onClick={() => moveStep(idx, 1)}
                      >
                        ↓
                      </button>
                      <button
                        type="button"
                        className="wf-step-mini-btn wf-step-mini-btn--danger"
                        aria-label={`Delete step ${stepNum}`}
                        disabled={disabled || steps.length <= minSteps}
                        onClick={() => removeStep(idx)}
                      >
                        ✕
                      </button>
                    </div>
                  </div>

                  {isExpanded && activeStep && (
                    <div
                      className="wf-step-inspector"
                      onDragOver={handleStepDragOver}
                      onDrop={handleStepDrop}
                    >
                      <div className="field-group">
                        <label
                          className="field-label"
                          htmlFor={`${idPrefix}-step-title`}
                        >
                          Step title (optional)
                        </label>
                        <input
                          id={`${idPrefix}-step-title`}
                          type="text"
                          className="text-input"
                          placeholder={
                            activeStep.kind === "checkpoint"
                              ? "e.g. Approve plan before coding"
                              : "e.g. Implement & run tests"
                          }
                          value={activeStep.title ?? ""}
                          disabled={disabled}
                          onKeyDown={guardImeEnterKeyDown}
                          onChange={(e) =>
                            patchActiveStep({ title: e.target.value })
                          }
                        />
                      </div>

                      {activeStep.kind === "agent_prompt" ? (
                        <>
                          <div className="field-group">
                            <span className="field-label">Session mode</span>
                            <div
                              className="wf-mode-segmented"
                              role="group"
                              aria-label="Session mode"
                            >
                              {(allowExistingSession
                                ? EXISTING_SESSION_MODES
                                : EDITABLE_SESSION_MODES
                              ).map((mode) => {
                                const selected =
                                  (activeStep.sessionMode ?? "continue") ===
                                  mode;
                                return (
                                  <button
                                    key={mode}
                                    type="button"
                                    className={`wf-mode-btn ${
                                      selected ? "wf-mode-btn--active" : ""
                                    }`}
                                    aria-pressed={selected}
                                    disabled={disabled}
                                    onClick={() =>
                                      patchActiveStep({ sessionMode: mode })
                                    }
                                  >
                                    {workflowSessionModeLabel(mode)}
                                  </button>
                                );
                              })}
                            </div>
                          </div>

                          {allowExistingSession &&
                            (activeStep.sessionMode ?? "continue") ===
                              "existing" && (
                              <div className="field-group">
                                <label
                                  className="field-label"
                                  htmlFor={`${idPrefix}-step-target-session`}
                                >
                                  Target session *
                                </label>
                                <select
                                  id={`${idPrefix}-step-target-session`}
                                  className="select-input"
                                  value={activeStep.targetSessionId ?? ""}
                                  disabled={disabled}
                                  onChange={(e) =>
                                    patchActiveStep({
                                      targetSessionId: e.target.value,
                                    })
                                  }
                                >
                                  <option value="">-- Select target session --</option>
                                  {targetSessions.map((item) => {
                                    const label = sessionDisplayTitle(
                                      item.session
                                    );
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
                                      <option
                                        value={activeStep.targetSessionId?.trim()}
                                      >
                                        {activeStep.targetSessionId?.trim()}{" "}
                                        (Unknown status)
                                      </option>
                                    )}
                                </select>
                                {targetSessions.length === 0 && (
                                  <p className="setting-hint">
                                    No eligible Antigravity session available to
                                    hand off to.
                                  </p>
                                )}
                              </div>
                            )}

                          {(!allowExistingSession ||
                            (activeStep.sessionMode ?? "continue") !==
                              "existing") &&
                            (availableModels.length > 0 || hasUnknownModel) && (
                              <div className="field-group">
                                <label
                                  className="field-label"
                                  htmlFor={`${idPrefix}-step-model`}
                                >
                                  Model (optional)
                                </label>
                                <select
                                  id={`${idPrefix}-step-model`}
                                  className="select-input"
                                  value={activeStep.model ?? ""}
                                  disabled={disabled}
                                  onChange={(e) =>
                                    patchActiveStep({ model: e.target.value })
                                  }
                                >
                                  <option value="">
                                    Default
                                    {defaultModelId
                                      ? ` (${defaultModelId})`
                                      : ""}
                                  </option>
                                  {availableModels.map((m) => (
                                    <option key={m.id} value={m.id}>
                                      {m.name}
                                    </option>
                                  ))}
                                  {hasUnknownModel && (
                                    <option value={customModel}>
                                      {customModel}
                                    </option>
                                  )}
                                </select>
                              </div>
                            )}

                          <div className="field-group">
                            <span className="field-label">Insert variable</span>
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
                              {canAttachStep
                                ? "Agent prompt (or attach files only)"
                                : "Agent prompt *"}
                            </label>
                            <textarea
                              ref={promptRef}
                              id={`${idPrefix}-step-prompt`}
                              className="text-area"
                              rows={4}
                              placeholder="Enter prompt... supports {{title}}, {{description}}, {{prev_output}}, {{checkpoint_note}}"
                              value={activeStep.prompt ?? ""}
                              disabled={disabled}
                              onChange={(e) => {
                                const next = e.target.value;
                                patchActiveStep({ prompt: next });
                                stepMention.syncCursor(
                                  next,
                                  e.target.selectionStart ?? next.length
                                );
                              }}
                              onSelect={syncStepMention}
                              onKeyUp={syncStepMention}
                              onClick={syncStepMention}
                              onKeyDown={handleStepPromptKeyDown}
                              onPaste={handleStepPromptPaste}
                            />
                          </div>

                          {canAttachStep && (
                            <div className="field-group wf-step-attachments">
                              <span className="field-label">Attachments</span>
                              <div className="chip-row">
                                {attachmentMode === "full" && (
                                  <>
                                    <button
                                      type="button"
                                      className="chip"
                                      disabled={disabled}
                                      onClick={() =>
                                        stepFileInputRef.current?.click()
                                      }
                                    >
                                      + File
                                    </button>
                                    <input
                                      ref={stepFileInputRef}
                                      type="file"
                                      accept={COMPOSER_FILE_ACCEPT}
                                      multiple
                                      hidden
                                      onChange={(e) => {
                                        const files = e.target.files;
                                        e.target.value = "";
                                        handleStepFilesPicked(files);
                                      }}
                                    />
                                  </>
                                )}
                                <button
                                  type="button"
                                  className="chip"
                                  disabled={disabled || !effectiveWorkspacePath}
                                  title={
                                    effectiveWorkspacePath
                                      ? "Insert workspace file reference (@)"
                                      : "Select a project to suggest @ files"
                                  }
                                  onClick={insertStepMentionTrigger}
                                >
                                  @ File
                                </button>
                              </div>
                              {!effectiveWorkspacePath && (
                                <p className="setting-hint">
                                  Select a project to suggest @ workspace files.
                                </p>
                              )}
                              <AttachmentStrip
                                items={attItems}
                                workspacePath={effectiveWorkspacePath}
                                disabled={disabled}
                                onRemove={stepAtt.removeAttachment}
                                onRetry={(clientId) =>
                                  void stepAtt.retryAttachment(clientId)
                                }
                                onPreviewImage={(image) =>
                                  setLightboxImage(image)
                                }
                              />
                              {stepMention.isOpen && (
                                <FileMentionPicker
                                  files={stepMention.files}
                                  loading={stepMention.loading}
                                  error={stepMention.error}
                                  truncated={stepMention.truncated}
                                  selectedIndex={stepMention.selectedIndex}
                                  query={stepMention.query?.query}
                                  onSelect={() => {
                                    const current = activeStep.prompt ?? "";
                                    const selection =
                                      stepMention.confirmSelection(current);
                                    stepMention.dismiss();
                                    if (selection) {
                                      stepAtt.addWorkspaceFile(selection.entry);
                                      patchActiveStep({
                                        prompt: selection.text,
                                      });
                                      window.requestAnimationFrame(() => {
                                        const el = promptRef.current;
                                        if (el) {
                                          el.focus();
                                          el.setSelectionRange(
                                            selection.cursor,
                                            selection.cursor
                                          );
                                        }
                                      });
                                    }
                                  }}
                                />
                              )}
                              {attError && (
                                <div
                                  className="banner banner--error"
                                  role="alert"
                                >
                                  <span>{attError}</span>
                                </div>
                              )}
                              {attNotice && (
                                <div
                                  className="banner banner--info"
                                  role="status"
                                >
                                  <span>{attNotice}</span>
                                </div>
                              )}
                            </div>
                          )}
                        </>
                      ) : activeStep.kind === "update_task_status" ? (
                        <p className="setting-hint">
                          Moves the linked Task to status “
                          {activeStep.targetStatus?.trim() || "review"}”
                          (automatically skipped if no Task is linked).
                        </p>
                      ) : (
                        <p className="setting-hint">
                          A Checkpoint step pauses the workflow here so you can
                          review results, add a note, or retry the previous
                          step.
                        </p>
                      )}
                    </div>
                  )}
                </div>

                {idx < steps.length - 1 && (
                  <div className="wf-flow-connector" aria-hidden="true">
                    ↓
                  </div>
                )}
              </div>
            );
          })}
        </div>
      )}

      <div
        className="wf-step-add-bar"
        role="group"
        aria-label="Add new step"
      >
        <button
          type="button"
          className="btn btn--sm wf-step-add-btn"
          disabled={addDisabled}
          onClick={() => addStep("agent_prompt", "continue")}
        >
          + Continue session
        </button>
        <button
          type="button"
          className="btn btn--sm wf-step-add-btn"
          disabled={addDisabled}
          onClick={() => addStep("agent_prompt", "new")}
        >
          + Open new session
        </button>
        <button
          type="button"
          className="btn btn--sm wf-btn-warn wf-step-add-btn"
          disabled={addDisabled}
          onClick={() => addStep("checkpoint")}
        >
          + Checkpoint
        </button>
        {showTaskStatusOption && (
          <button
            type="button"
            className="btn btn--sm wf-step-add-btn"
            disabled={addDisabled}
            onClick={() => addStep("update_task_status")}
          >
            + Update Task
          </button>
        )}
      </div>

      <ImageLightboxModal
        image={lightboxImage}
        onClose={() => setLightboxImage(null)}
      />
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
  const [attStripNotice, setAttStripNotice] = useState<string | null>(null);

  const wasOpenRef = useRef(false);
  const composingRef = useRef(false);

  const projectOptions = useMemo(
    () => collectWorkflowProjectOptions(projects, sessions),
    [projects, sessions]
  );

  // Workspace used for `@` mention lookup inside template step editors.
  const templateWorkspacePath = useMemo(() => {
    const preferred = defaultProjectName.trim();
    if (preferred) {
      const matched = projectOptions.find(
        (opt) =>
          normalizeProjectKey(opt.projectName) ===
          normalizeProjectKey(preferred)
      );
      if (matched) return matched.workspacePath;
    }
    return projectOptions[0]?.workspacePath ?? "";
  }, [defaultProjectName, projectOptions]);

  const applySanitizedSteps = (raw: readonly WorkflowStepSpec[] | null | undefined) => {
    const { steps: cleaned, strippedUploadCount } =
      stripUploadAttachmentsFromSteps(raw);
    setSteps(cleaned);
    setAttStripNotice(
      strippedUploadCount > 0
        ? `Removed ${strippedUploadCount} uploaded file(s) — templates only support @ workspace files.`
        : null
    );
  };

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
        applySanitizedSteps(initialTemplate.steps);
        setActiveStepIndex(0);
      } else {
        setName(initialName);
        setDescription("");
        setDefaultProjectName("");
        setAutoApprove(false);
        if (initialSteps && initialSteps.length > 0) {
          applySanitizedSteps(initialSteps);
        } else {
          setSteps([makeDefaultStepSpec("agent_prompt")]);
          setAttStripNotice(null);
        }
        setActiveStepIndex(0);
      }
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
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
      setError(built.error ?? "Invalid template data.");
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
      setError(formatApiError(err, "Failed to save workflow template."));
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
          isEditing ? "Edit Workflow Template" : "New Workflow Template"
        }
      >
        <div className="sheet-handle" />
        <div className="sheet-header">
          <h3 className="sheet-title">
            {isEditing ? "Edit Workflow Template" : "New Workflow Template"}
          </h3>
          <button
            type="button"
            className="icon-btn"
            aria-label="Close"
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
          {attStripNotice && (
            <div className="banner banner--info" role="status">
              <span>{attStripNotice}</span>
            </div>
          )}

          <div className="field-group">
            <div className="action-section-head">
              <label className="field-label" htmlFor="wf-tpl-name">
                Template Name *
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
              placeholder="e.g. Code → Review in new session → Approve"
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
              Description (optional)
            </label>
            <input
              id="wf-tpl-desc"
              type="text"
              className="text-input"
              placeholder="Brief description of this workflow..."
              value={description}
              disabled={submitting}
              onKeyDown={guardImeEnterKeyDown}
              onChange={(e) => setDescription(e.target.value)}
            />
          </div>

          <div className="field-group">
            <span className="field-label">Default project</span>
            <div className="chip-row">
              <button
                type="button"
                className={`chip ${
                  defaultProjectName.trim() === "" ? "chip--active" : ""
                }`}
                disabled={submitting}
                onClick={() => setDefaultProjectName("")}
              >
                Any project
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
              <span className="option-name">Default Auto-Approve</span>
              <span className="option-desc">
                Automatically approve agent permission requests when running
                this template.
              </span>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={autoApprove}
              aria-label="Default Auto-Approve"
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
            showTaskStatusOption
            attachmentMode="workspace_only"
            workspacePath={templateWorkspacePath}
          />

          <div className="action-btn-row">
            <button
              type="button"
              className="btn"
              disabled={submitting}
              onClick={onClose}
            >
              Cancel
            </button>
            <button
              type="submit"
              className="btn btn--primary"
              disabled={submitting || nameTooLong}
            >
              {submitting
                ? "Saving..."
                : isEditing
                  ? "Save Changes"
                  : "Create Template"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
