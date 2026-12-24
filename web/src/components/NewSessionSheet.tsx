import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ClipboardEvent,
  type DragEvent,
  type FormEvent,
  type KeyboardEvent,
} from "react";
import {
  createSession,
  deleteAttachment,
  formatApiError,
  uploadAttachment,
} from "../api";
import {
  extractClipboardFiles,
  hasTransferFiles,
  type ComposerAttachmentItem,
} from "../lib/attachments";
import { CodingAgentIcon } from "./CodingAgentIcon";
import {
  agentDisplayName,
  buildCreateSessionAgentFields,
  CLINE_IMAGE_UNSUPPORTED_MESSAGE,
  defaultModelIdForAgent,
  fileAcceptForAgent,
  formatModelOptionLabel,
  hasImageAttachment,
  modelsForAgent,
  partitionDeviceFilesForAgent,
  supportsImagesForAgent,
  type SelectableAgentType,
} from "../lib/agents";
import {
  buildSubagentHiddenContext,
  getScopedSubagents,
  parseLeadingSubagentMention,
  resolveExtensionModelBinding,
} from "../lib/extensions";
import { useComposerAttachments } from "../lib/useComposerAttachments";
import { useFileMentionPicker } from "../lib/useFileMentionPicker";
import {
  normalizePathForCompare,
  sessionDisplayTitle,
  sortSessionGroups,
  type AgentModelCatalog,
  type AgentModelInfo,
  type ExtensionsSummary,
  type Project,
  type Session,
  type SessionGroup,
} from "../types";
import { AttachmentStrip } from "./AttachmentStrip";
import { FileMentionPicker } from "./FileMentionPicker";
import { ImageLightboxModal } from "./ImageLightboxModal";
import { useVoiceRuntime } from "../lib/useVoiceRuntime";
import { appendTranscriptToPrompt } from "../lib/voiceDispatch";

interface NewSessionSheetProps {
  open: boolean;
  projects: Project[];
  groups: SessionGroup[];
  availableModels: AgentModelInfo[];
  defaultModelId: string | null;
  modelsCatalog?: AgentModelCatalog;
  refreshingModels?: boolean;
  onRefreshModels?: () => Promise<void> | void;
  extensionsSummary?: ExtensionsSummary;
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
  modelsCatalog,
  refreshingModels = false,
  onRefreshModels,
  extensionsSummary,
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
  const [agentType, setAgentType] = useState<SelectableAgentType>("antigravity");
  const [prompt, setPrompt] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [localError, setLocalError] = useState<string | null>(null);
  const [dismissedSubagentPrompt, setDismissedSubagentPrompt] = useState<string | null>(null);
  const [attItems, setAttItems] = useState<ComposerAttachmentItem[]>([]);
  const [lightboxImage, setLightboxImage] = useState<{
    src: string;
    name: string;
  } | null>(null);
  const wasOpenRef = useRef(false);
  const wsComposingRef = useRef(false);
  const projectsRef = useRef(projects);
  projectsRef.current = projects;
  const promptRef = useRef<HTMLTextAreaElement | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const voice = useVoiceRuntime();

  const att = useComposerAttachments({
    items: attItems,
    onChange: setAttItems,
    uploadAttachment,
    deleteAttachment,
    onError: (msg) => setLocalError(msg),
  });

  const mention = useFileMentionPicker({
    workspacePath,
    enabled: open && workspacePath.trim().length > 0,
    onError: (msg) => setLocalError(msg),
  });

  useEffect(() => {
    const wasOpen = wasOpenRef.current;
    wasOpenRef.current = open;
    if (open && !wasOpen) {
      setLocalError(null);
      setAgentType("antigravity");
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

  // Drop stale `@` workspace chips when the workspace path changes (uploads stay).
  const prevWorkspacePathRef = useRef(workspacePath);
  useEffect(() => {
    const prev = prevWorkspacePathRef.current;
    prevWorkspacePathRef.current = workspacePath;
    if (prev === workspacePath) return;
    setAttItems((items) =>
      items.filter((item) => item.attachment?.kind !== "workspace")
    );
  }, [workspacePath]);

  // Clean up draft uploads and stop voice dictation whenever the sheet closes.
  useEffect(() => {
    if (open) return;
    voice.stopListening();
    att.clearAttachments({ deleteDrafts: true });
    setAttItems([]);
    mention.dismiss();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  const isSubSession = Boolean(presetParentSession);
  const effectiveAgentType: SelectableAgentType = isSubSession
    ? "antigravity"
    : agentType;

  const syncMentionFromTextarea = useCallback(() => {
    const el = promptRef.current;
    if (!el) return;
    mention.syncCursor(prompt, el.selectionStart ?? prompt.length);
  }, [mention, prompt]);

  const handlePromptKeyDown = useCallback(
    (e: KeyboardEvent<HTMLTextAreaElement>) => {
      if (!mention.handleKeyDown(e.key)) return;
      e.preventDefault();
      if (e.key === "Enter" || e.key === "Tab") {
        const selection = mention.confirmSelection(prompt);
        if (selection) {
          mention.dismiss();
          att.addWorkspaceFile(selection.entry);
          setPrompt(selection.text);
          window.requestAnimationFrame(() => {
            const el = promptRef.current;
            if (el) {
              el.focus();
              el.setSelectionRange(selection.cursor, selection.cursor);
            }
          });
        }
      }
    },
    [mention, prompt, att]
  );

  const addDeviceFilesForAgent = useCallback(
    (files: File[]) => {
      if (files.length === 0) return;
      const { allowed, rejectedImageCount } = partitionDeviceFilesForAgent(
        effectiveAgentType,
        files
      );
      if (rejectedImageCount > 0) {
        setLocalError(CLINE_IMAGE_UNSUPPORTED_MESSAGE);
      }
      if (allowed.length > 0) {
        void att.addDeviceFiles(allowed);
      }
    },
    [effectiveAgentType, att]
  );

  const handlePromptPaste = useCallback(
    (e: ClipboardEvent<HTMLTextAreaElement>) => {
      const files = extractClipboardFiles(e.clipboardData);
      if (files.length === 0) return;
      e.preventDefault();
      addDeviceFilesForAgent(files);
    },
    [addDeviceFilesForAgent]
  );

  const handlePromptDragOver = useCallback((e: DragEvent) => {
    if (hasTransferFiles(e.dataTransfer)) {
      e.preventDefault();
      e.dataTransfer.dropEffect = "copy";
    }
  }, []);

  const handlePromptDrop = useCallback(
    (e: DragEvent) => {
      const files = Array.from(e.dataTransfer?.files ?? []);
      if (files.length === 0) return;
      e.preventDefault();
      addDeviceFilesForAgent(files);
    },
    [addDeviceFilesForAgent]
  );

  const insertAtTrigger = useCallback(() => {
    const el = promptRef.current;
    const pos = el?.selectionStart ?? prompt.length;
    const nextText = `${prompt.slice(0, pos)}@${prompt.slice(pos)}`;
    setPrompt(nextText);
    window.requestAnimationFrame(() => {
      const ta = promptRef.current;
      if (ta) {
        ta.focus();
        ta.setSelectionRange(pos + 1, pos + 1);
        mention.syncCursor(nextText, pos + 1);
      }
    });
  }, [prompt, mention]);

  if (!open) return null;

  const displayedError = localError ?? pendingCreateError;
  const isClineAgent = !isSubSession && agentType === "cline";
  const agentModels = modelsForAgent(
    modelsCatalog,
    effectiveAgentType,
    availableModels
  );
  const agentDefaultModelId = defaultModelIdForAgent(
    modelsCatalog,
    effectiveAgentType,
    defaultModelId
  );
  const agentSupportsImages = supportsImagesForAgent(effectiveAgentType);
  const agentName = agentDisplayName(effectiveAgentType);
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
    const readyAttachments = att.readyAttachments;
    if (!ws) {
      setLocalError("Vui lòng chọn dự án hoặc nhập đường dẫn workspace.");
      return;
    }
    if (!trimmedPrompt && readyAttachments.length === 0) {
      setLocalError("Vui lòng nhập yêu cầu ban đầu hoặc đính kèm tệp.");
      return;
    }
    if (attItems.some((item) => item.status !== "ready")) {
      setLocalError("Vui lòng đợi tải lên xong hoặc xóa các tệp bị lỗi.");
      return;
    }
    if (!agentSupportsImages && hasImageAttachment(readyAttachments)) {
      setLocalError(CLINE_IMAGE_UNSUPPORTED_MESSAGE);
      return;
    }

    setSubmitting(true);
    setLocalError(null);
    onClearPendingCreateError();
    onMarkSubmitting(true);

    try {
      const scopedSubs = getScopedSubagents(
        extensionsSummary?.subagents ?? [],
        ws
      );
      const mentionMatch =
        dismissedSubagentPrompt === prompt
          ? null
          : parseLeadingSubagentMention(trimmedPrompt, scopedSubs);
      const subBinding = mentionMatch
        ? resolveExtensionModelBinding(
            mentionMatch.subagent.modelBinding,
            effectiveAgentType
          )
        : null;
      const agentFields = buildCreateSessionAgentFields(
        (subBinding?.agentType as SelectableAgentType) ?? effectiveAgentType,
        subBinding?.model || model
      );
      await createSession({
        workspacePath: ws,
        prompt: mentionMatch ? mentionMatch.body || trimmedPrompt : trimmedPrompt,
        ...agentFields,
        parentSessionId: presetParentSession
          ? presetParentSession.id
          : undefined,
        groupId: !presetParentSession && groupId ? groupId : undefined,
        attachments:
          readyAttachments.length > 0 ? readyAttachments : undefined,
        hiddenContext: mentionMatch
          ? buildSubagentHiddenContext(mentionMatch.subagent)
          : undefined,
      });
      setPrompt("");
      setDismissedSubagentPrompt(null);
      // Bound server-side — clear chips without deleting drafts.
      att.clearAttachments();
      setAttItems([]);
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
          isSubSession
            ? "Tạo phiên con mới"
            : `Tạo phiên ${agentName} mới`
        }
      >
        <div className="sheet-handle" />
        <div className="sheet-header">
          <h3 className="sheet-title">
            {isSubSession
              ? "Tạo phiên con mới"
              : `Tạo phiên ${agentName} mới`}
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

          {!isSubSession && (
            <div className="field-group">
              <span className="field-label">Agent</span>
              <div className="chip-row" role="radiogroup" aria-label="Chọn agent">
                {(
                  [
                    ["antigravity", "Antigravity"],
                    ["cline", "Cline"],
                    ["cursor", "Grok Build"],
                    ["devin", "Devin"],
                    ["opencode", "OpenCode"],
                    ["codex", "Codex"],
                  ] as const
                ).map(([id, label]) => (
                  <button
                    key={id}
                    type="button"
                    role="radio"
                    aria-checked={agentType === id}
                    className={`chip ${agentType === id ? "chip--active" : ""}`}
                    disabled={submitting}
                    onClick={() => {
                      setAgentType(id);
                      setModel("");
                      if (!supportsImagesForAgent(id)) {
                        setAttItems((items) =>
                          items.filter((item) => !item.isImage)
                        );
                      }
                    }}
                  >
                    <CodingAgentIcon agentType={id} size={13} />
                    <span>{label}</span>
                  </button>
                ))}
              </div>
              {isClineAgent && (
                <span className="detail-header-hint">
                  Cline chỉ nhận tệp văn bản, không nhận ảnh.
                </span>
              )}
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

          <div className="field-group">
            <div
              style={{
                display: "flex",
                alignItems: "center",
                justifyContent: "space-between",
                gap: "8px",
              }}
            >
              <label className="field-label" htmlFor="new-model-select">
                Model ({agentName})
              </label>
              {onRefreshModels && (
                <button
                  type="button"
                  className="chip"
                  disabled={submitting || refreshingModels}
                  onClick={() => void onRefreshModels()}
                >
                  {refreshingModels ? "Đang tải..." : "Làm mới"}
                </button>
              )}
            </div>
            <select
              id="new-model-select"
              className="select-input"
              value={model}
              onChange={(e) => setModel(e.target.value)}
              disabled={submitting}
            >
              <option value="">
                Mặc định
                {agentDefaultModelId ? ` (${agentDefaultModelId})` : ""}
              </option>
              {agentModels.map((m) => (
                <option key={m.id} value={m.id}>
                  {formatModelOptionLabel(m)}
                </option>
              ))}
            </select>
          </div>

          <div
            className="field-group"
            onDragOver={handlePromptDragOver}
            onDrop={handlePromptDrop}
          >
            <label className="field-label" htmlFor="new-prompt">
              Prompt ban đầu
            </label>
            <AttachmentStrip
              items={attItems}
              workspacePath={workspacePath}
              disabled={submitting}
              onRemove={att.removeAttachment}
              onRetry={(clientId) => void att.retryAttachment(clientId)}
              onPreviewImage={(image) => setLightboxImage(image)}
            />
            {mention.isOpen && (
              <FileMentionPicker
                files={mention.files}
                loading={mention.loading}
                error={mention.error}
                truncated={mention.truncated}
                selectedIndex={mention.selectedIndex}
                query={mention.query?.query}
                onSelect={() => {
                  const selection = mention.confirmSelection(prompt);
                  mention.dismiss();
                  if (selection) {
                    att.addWorkspaceFile(selection.entry);
                    setPrompt(selection.text);
                    window.requestAnimationFrame(() => {
                      const el = promptRef.current;
                      if (el) {
                        el.focus();
                        el.setSelectionRange(selection.cursor, selection.cursor);
                      }
                    });
                  }
                }}
              />
            )}
            <div className="composer-toolbar" style={{ marginBottom: 6 }}>
              <button
                type="button"
                className="composer-pill"
                disabled={submitting}
                title={
                  !agentSupportsImages
                    ? "Đính kèm tệp văn bản (Cline không nhận ảnh)"
                    : "Đính kèm ảnh hoặc tệp"
                }
                onClick={() => fileInputRef.current?.click()}
              >
                <span>{!agentSupportsImages ? "📎 Tệp" : "📎 Ảnh/Tệp"}</span>
              </button>
              <button
                type="button"
                className="composer-pill"
                disabled={submitting || workspacePath.trim().length === 0}
                title={
                  workspacePath.trim().length === 0
                    ? "Chọn workspace trước để dùng @ mention tệp"
                    : "Chèn tham chiếu tệp workspace (@)"
                }
                onClick={insertAtTrigger}
              >
                <span>@ File</span>
              </button>
              {voice.voiceSettings.enabled && voice.capabilities.sttSupported && (
                <button
                  type="button"
                  className={`composer-pill ${voice.listening ? "is-listening" : ""}`}
                  disabled={submitting}
                  aria-pressed={voice.listening}
                  onClick={() => {
                    if (voice.listening) {
                      voice.stopListening();
                    } else {
                      voice.startListening((transcript) => {
                        setPrompt((prev) => appendTranscriptToPrompt(prev, transcript));
                      });
                    }
                  }}
                >
                  <span>{voice.listening ? "⏹ Dừng nói" : "🎤 Nói yêu cầu"}</span>
                </button>
              )}
              <input
                ref={fileInputRef}
                type="file"
                accept={fileAcceptForAgent(effectiveAgentType)}
                multiple
                hidden
                onChange={(e) => {
                  const files = e.target.files;
                  e.target.value = "";
                  if (files && files.length > 0) {
                    addDeviceFilesForAgent(Array.from(files));
                  }
                }}
              />
            </div>
            {(() => {
              const scopedSubs = getScopedSubagents(
                extensionsSummary?.subagents ?? [],
                workspacePath
              );
              const match =
                dismissedSubagentPrompt === prompt
                  ? null
                  : parseLeadingSubagentMention(prompt, scopedSubs);
              if (!match) return null;
              return (
                <div className="ext-composer-pill ext-composer-pill--subagent">
                  <span>
                    Chuyển tới <strong>@{match.subagent.handle}</strong> ·{" "}
                    {match.subagent.name}
                    {match.subagent.permissionMode === "read_only" && (
                      <span className="ext-badge ext-badge--ro">Read-only</span>
                    )}
                  </span>
                  <button
                    type="button"
                    className="ext-chip-action"
                    onClick={() => setDismissedSubagentPrompt(prompt)}
                  >
                    Gửi dạng text thường
                  </button>
                </div>
              );
            })()}
            <textarea
              id="new-prompt"
              ref={promptRef}
              className="text-area"
              rows={4}
              placeholder={`Mô tả công việc bạn muốn ${agentName} thực hiện...`}
              value={prompt}
              onChange={(e) => {
                const next = e.target.value;
                setPrompt(next);
                mention.syncCursor(next, e.target.selectionStart ?? next.length);
              }}
              onSelect={syncMentionFromTextarea}
              onKeyUp={syncMentionFromTextarea}
              onClick={syncMentionFromTextarea}
              onKeyDown={handlePromptKeyDown}
              onPaste={handlePromptPaste}
              disabled={submitting}
            />
          </div>

          <button
            type="submit"
            className="btn btn--primary"
            disabled={
              submitting ||
              workspacePath.trim().length === 0 ||
              (prompt.trim().length === 0 && att.readyAttachments.length === 0) ||
              attItems.some((item) => item.status !== "ready")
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
      <ImageLightboxModal
        image={lightboxImage}
        onClose={() => setLightboxImage(null)}
      />
    </div>
  );
}
