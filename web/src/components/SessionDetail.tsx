import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
} from "react";
import {
  buildAttachmentContentUrl,
  createLabel,
  createSession,
  decidePermission,
  deleteAttachment,
  deleteSession,
  formatApiError,
  getSessionMessages,
  getSkills,
  moveSessionProject,
  openInEditor,
  openProjectFolder,
  pauseWorkflowRun,
  pinSession,
  renameSession,
  resumeWorkflowRun,
  sendSessionPrompt,
  setAutoApprove,
  setSessionGroup,
  setSessionLabels,
  setSessionLifecycle,
  setSessionParent,
  startWorkflowRun,
  stopSession,
  stopSubagent,
  uploadAttachment,
} from "../api";
import {
  COMPOSER_FILE_ACCEPT,
  extractClipboardFiles,
  hasTransferFiles,
  type ComposerAttachmentItem,
} from "../lib/attachments";
import {
  formatContextUsageBadge,
  formatContextUsageBreakdown,
  resolveSessionContextUsage,
} from "../lib/contextUsage";
import {
  agentDisplayName,
  canBranchOrCreateSubSession,
  CLINE_IMAGE_UNSUPPORTED_MESSAGE,
  defaultModelIdForAgent,
  fileAcceptForAgent,
  hasImageAttachment,
  isModelReadOnlyAgent,
  isPromptCapableAgent,
  modelsForAgent,
  partitionDeviceFilesForAgent,
  formatModelShortLabel,
  resolveSessionModelForTargetAgent,
  SUPPORTED_AGENT_OPTIONS,
  supportsImagesForAgent,
} from "../lib/agents";
import {
  buildSubagentHiddenContext,
  extensionAgentLabel,
  formatModelBindingSummary,
  getScopedSubagents,
  parseLeadingSubagentMention,
  resolveExtensionModelBinding,
  resolveSkillModelAutoApply,
  type SkillModelHint,
} from "../lib/extensions";
import { useComposerAttachments } from "../lib/useComposerAttachments";
import { useFileMentionPicker } from "../lib/useFileMentionPicker";
import {
  applyFileMentionSelection,
  applySlashSkillSelection,
  applySubagentMentionSelection,
  extractActiveSlashCommandQuery,
  type ActiveFileMentionQuery,
} from "../lib/promptMentions";
import { formatJsonPretty, formatTime, mergeMessages } from "../lib/format";
import {
  extractQuestionsFromMessage,
  extractQuestionsFromPermission,
  type QuestionWizardDraft,
} from "../lib/questions";
import { matchesSearchQuery } from "../lib/search";
import {
  effectiveSubagentStatus,
  subagentDisplayName,
  subagentStatusLabel,
} from "../lib/subagents";
import {
  buildAttachedWorkflowRunInput,
  canSubmitComposer,
  getActiveWorkflowForSession,
  isSessionLockedByWorkflow,
  resolveComposerSubmitMode,
  shouldShowComposerSendButton,
  workflowRunProgressLabel,
  workflowRunStatusLabel,
  type WorkflowAttachDraft,
} from "../lib/workflows";
import {
  countUnicodeChars,
  formatBranchOriginBanner,
  getLabelColorClass,
  getLifecycleLabel,
  groupsForSession,
  hasActiveSubagent,
  isSessionPinned,
  isSubagentActive,
  MAX_LABEL_NAME_CHARS,
  MAX_LABELS_PER_SESSION,
  MAX_SESSION_TITLE_CHARS,
  normalizePathForCompare,
  resolveRootSession,
  resolveSessionLabels,
  SESSION_LIFECYCLE_ORDER,
  sessionDisplayTitle,
  type AgentModelCatalog,
  type AgentModelInfo,
  type AgentType,
  type AskQuestionAnswer,
  type AutoApproveConfig,
  type AutoApproveScope,
  type ChatMessage,
  type CustomSubagent,
  type EditorsSnapshot,
  type ExtensionsSummary,
  type LabelColor,
  type PendingPermissionInfo,
  type Project,
  type PromptAttachment,
  type ServerStreamingTurn,
  type Session,
  type SessionGroup,
  type SessionLabel,
  type SessionLifecycleState,
  type SkillInfo,
  type SubagentInfo,
  type WorkflowRun,
  type WorkflowTemplate,
} from "../types";
import { AttachmentStrip } from "./AttachmentStrip";
import { BranchDivider } from "./BranchDivider";
import { CodingAgentIcon } from "./CodingAgentIcon";
import { CollapsibleBlock } from "./CollapsibleBlock";
import { DiffPanel } from "./DiffPanel";
import { FileMentionPicker } from "./FileMentionPicker";
import { SlashSkillPicker } from "./SlashSkillPicker";
import { ImageLightboxModal } from "./ImageLightboxModal";
import { LabelColorPicker } from "./LabelColorPicker";
import { MarkdownContent } from "./MarkdownContent";
import { MarkdownFileChips } from "./MarkdownFileChips";
import { MarkdownPanel } from "./MarkdownPanel";
import { MessageQuestionsList } from "./MessageQuestionsList";
import { extractMarkdownToolFiles } from "../lib/markdownFiles";
import { PermissionCard } from "./PermissionCard";
import { QuestionWizardCard } from "./QuestionWizardCard";
import { ReplySuggestionBar } from "./ReplySuggestionBar";
import {
  replySuggestionMessageKey,
  shouldShowReplySuggestions,
} from "../lib/replySuggestions";
import { ScrollToBottomButton } from "./ScrollToBottomButton";
import { StreamingTurnView } from "./StreamingTurnView";
import { ToolGroup } from "./ToolGroup";
import { streamingTurnWatchKey } from "../lib/streamingTurn";
import {
  buildChatStreamItems,
  shouldAutoLoadOlder,
  shouldHideRedundantSubagentToolBlock,
  shouldRenderMessageContent,
  type ResolvedInlineSubagent,
} from "../lib/chatStream";
import {
  WorkflowAttachBar,
} from "./WorkflowAttachBar";
import {
  ArrowLeftIcon,
  ArrowUpIcon,
  CommandIcon,
  FileTextIcon,
  MicIcon,
  MoreHorizontalIcon,
  PaperclipIcon,
  PlusIcon,
  SettingsIcon,
  StopSquareIcon,
  VolumeIcon,
  VolumeOffIcon,
  WorkflowIcon,
} from "./MobileIcons";
import { WorkflowCheckpointCard } from "./WorkflowCheckpointCard";
import { StatusSpinner } from "./StatusSpinner";
import { VoiceStatusStrip } from "./VoiceStatusStrip";
import { useVoiceRuntime } from "../lib/useVoiceRuntime";
import {
  appendTranscriptToPrompt,
  dispatchVoiceTranscript,
} from "../lib/voiceDispatch";
import { sanitizeForSpeech } from "../lib/voiceSanitizer";
import { buildQuestionAnswers, formatAnswerSummary } from "../lib/questions";

export { PermissionCard } from "./PermissionCard";

type DetailTab = "chat" | "diff" | "files";
type SheetFocusSection =
  | "overview"
  | "lifecycle"
  | "labels"
  | "group"
  | "hierarchy"
  | "project"
  | "delete";

interface SessionDetailProps {
  session: Session;
  sessions: Session[];
  labels: SessionLabel[];
  groups: SessionGroup[];
  projects: Project[];
  pendingPermissions: PendingPermissionInfo[];
  streamingTurn: ServerStreamingTurn | null;
  streamingTurns?: Readonly<Record<string, ServerStreamingTurn>>;
  availableModels: AgentModelInfo[];
  defaultModelId: string | null;
  modelsCatalog?: AgentModelCatalog;
  refreshingModels?: boolean;
  onRefreshModels?: () => Promise<void> | void;
  sessionError: string | null;
  refreshSignal: number;
  autoApprove: AutoApproveConfig;
  workflowRuns: WorkflowRun[];
  workflowTemplates: WorkflowTemplate[];
  editors?: EditorsSnapshot | null;
  extensionsSummary?: ExtensionsSummary;
  pendingCreateError: string | null;
  onClearPendingCreateError: () => void;
  onMarkBranchSubmitting: (active: boolean) => void;
  onAutoApproveUpdated: (config: AutoApproveConfig) => void;
  onSessionPatched: (updated: Session) => void;
  onLabelUpserted: (label: SessionLabel) => void;
  onMetadataUpdated: () => Promise<void>;
  onSessionDeleted: (sessionId: string) => Promise<void>;
  onSelectSession: (sessionId: string) => void;
  onOpenSubSession: (parentSession: Session) => void;
  onOpenSubagent: (parentSessionId: string, subagentId: string) => void;
  onOpenWorkflowRun: (runId: string) => void;
  onOpenRunWorkflow: (attachSessionId: string) => void;
  onBack: () => void;
  onClearSessionError: () => void;
}

function branchPreviewSnippet(msg: ChatMessage): string {
  const raw =
    msg.content.trim() ||
    (msg.toolName.trim() ? `Tool: ${msg.toolName.trim()}` : "") ||
    msg.thinking.trim() ||
    (msg.role === "user" ? "User message" : "Agent response");
  const collapsed = raw.replace(/\s+/g, " ").trim();
  const chars = Array.from(collapsed);
  if (chars.length <= 120) return collapsed;
  return `${chars.slice(0, 120).join("")}…`;
}

function MsgAttachmentThumb({
  src,
  name,
  onPreview,
}: {
  src: string;
  name: string;
  onPreview: (image: { src: string; name: string }) => void;
}) {
  const [failed, setFailed] = useState(false);
  if (failed) {
    return (
      <button
        type="button"
        className="msg-attachment-chip"
        onClick={() => onPreview({ src, name })}
        title={name}
      >
        🖼 {name}
      </button>
    );
  }
  return (
    <button
      type="button"
      className="msg-attachment-thumb"
      onClick={() => onPreview({ src, name })}
      title={name}
      aria-label={`Preview ${name}`}
    >
      <img
        src={src}
        alt={name}
        loading="lazy"
        onError={() => setFailed(true)}
      />
    </button>
  );
}

function MessageAttachments({
  attachments,
  sessionId,
  workspacePath,
  onPreview,
  onOpenFile,
}: {
  attachments: PromptAttachment[];
  sessionId: string;
  workspacePath: string;
  onPreview: (image: { src: string; name: string }) => void;
  onOpenFile?: (path: string) => void;
}) {
  if (!attachments || attachments.length === 0) return null;
  return (
    <div className="msg-attachments">
      {attachments.map((att, idx) => {
        const name = att.name || att.relPath || "attachment";
        const url = buildAttachmentContentUrl(att, { sessionId, workspacePath });
        const key = `${att.id || att.kind}-${att.relPath || att.name}-${idx}`;
        if (att.isImage && url) {
          return (
            <MsgAttachmentThumb
              key={key}
              src={url}
              name={name}
              onPreview={onPreview}
            />
          );
        }
        if (!att.isImage && att.kind === "workspace" && att.relPath && onOpenFile) {
          return (
            <button
              key={key}
              type="button"
              className="msg-attachment-chip msg-attachment-chip--clickable"
              title={`Open ${att.relPath}`}
              onClick={() => onOpenFile(att.relPath!)}
            >
              📄 {name}
            </button>
          );
        }
        return (
          <span key={key} className="msg-attachment-chip" title={att.relPath || name}>
            {att.isImage ? "🖼" : "📄"} {name}
          </span>
        );
      })}
    </div>
  );
}

type SubagentDisplayItem = Pick<
  SubagentInfo,
  "id" | "name" | "role" | "status" | "summary" | "activity" | "nestingDepth" | "hasPendingPermission"
>;

function SubagentItemRow({
  parentSessionId,
  sub,
  isStopping,
  onOpenSubagent,
  onStopSubagent,
}: {
  parentSessionId: string;
  sub: SubagentDisplayItem;
  isStopping: boolean;
  onOpenSubagent: (parentSessionId: string, subagentId: string) => void;
  onStopSubagent: (subagentId: string) => void;
}) {
  const isActive = isSubagentActive(sub);
  const st = effectiveSubagentStatus(sub);
  const displayName = subagentDisplayName(sub.id, sub);
  const role = sub.role?.trim() ?? "";
  const nestingDepth = sub.nestingDepth ?? 0;
  const detailText =
    (sub.status === "running" ? sub.activity?.trim() : "") ||
    sub.summary?.trim() ||
    sub.activity?.trim() ||
    "";

  return (
    <div className={`subagent-row subagent-row--${st}`}>
      <button
        type="button"
        className="subagent-row-open"
        onClick={() => onOpenSubagent(parentSessionId, sub.id)}
      >
        <span
          className={`subagent-dot subagent-dot--${st}`}
          aria-hidden="true"
        />
        <span className="subagent-row-main">
          <span className="subagent-row-title-line">
            <span className="subagent-row-name">{displayName}</span>
            {role.length > 0 && (
              <span className="subagent-role-badge">{role}</span>
            )}
            {nestingDepth > 1 && (
              <span className="subagent-depth-badge">L{nestingDepth}</span>
            )}
          </span>
          {detailText.length > 0 && (
            <span className="subagent-row-summary">{detailText}</span>
          )}
        </span>
        <span className={`subagent-row-state subagent-row-state--${st}`}>
          {subagentStatusLabel(sub)}
        </span>
        <span className="subagent-row-chevron" aria-hidden="true">
          ›
        </span>
      </button>

      {isActive && (
        <button
          type="button"
          className="btn btn--danger subagent-stop-btn"
          disabled={isStopping}
          aria-label={`Stop ${displayName}`}
          onClick={() => onStopSubagent(sub.id)}
        >
          {isStopping ? "..." : "■ Stop"}
        </button>
      )}
    </div>
  );
}

function InlineSubagentGroup({
  parentSessionId,
  items,
  stoppingIds,
  onOpenSubagent,
  onStopSubagent,
}: {
  parentSessionId: string;
  items: readonly ResolvedInlineSubagent[];
  stoppingIds: Record<string, boolean>;
  onOpenSubagent: (parentSessionId: string, subagentId: string) => void;
  onStopSubagent: (subagentId: string) => void;
}) {
  if (items.length === 0) return null;

  if (items.length === 1) {
    const item = items[0];
    return (
      <section
        className="inline-subagents-group inline-subagents-group--single"
        aria-label={`Subagent ${subagentDisplayName(item.id, item)}`}
      >
        <SubagentItemRow
          parentSessionId={parentSessionId}
          sub={item}
          isStopping={Boolean(stoppingIds[item.id])}
          onOpenSubagent={onOpenSubagent}
          onStopSubagent={onStopSubagent}
        />
      </section>
    );
  }

  const activeCount = items.filter((item) => isSubagentActive(item)).length;
  const hasWaitingPerm = items.some(
    (item) =>
      isSubagentActive(item) &&
      (item.hasPendingPermission || item.status === "waiting_permission")
  );

  return (
    <section
      className="inline-subagents-group"
      aria-label={`${items.length} subagents`}
    >
      <div className="inline-subagents-head">
        <span className="inline-subagents-title">
          {items.length} subagents
        </span>
        {activeCount > 0 && (
          <span
            className={`subagents-count-pill ${
              hasWaitingPerm
                ? "subagents-count-pill--warn"
                : "subagents-count-pill--run"
            }`}
          >
            {activeCount} running
          </span>
        )}
      </div>
      <div className="inline-subagents-list">
        {items.map((item) => (
          <SubagentItemRow
            key={item.id}
            parentSessionId={parentSessionId}
            sub={item}
            isStopping={Boolean(stoppingIds[item.id])}
            onOpenSubagent={onOpenSubagent}
            onStopSubagent={onStopSubagent}
          />
        ))}
      </div>
    </section>
  );
}

function SubagentsCard({
  session,
  subagents,
  stoppingIds,
  idleExpanded,
  finishedExpanded,
  onToggleIdleExpanded,
  onToggleFinishedExpanded,
  onOpenSubagent,
  onStopSubagent,
}: {
  session: Session;
  subagents: readonly SubagentInfo[];
  stoppingIds: Record<string, boolean>;
  idleExpanded: boolean;
  finishedExpanded: boolean;
  onToggleIdleExpanded: () => void;
  onToggleFinishedExpanded: () => void;
  onOpenSubagent: (parentSessionId: string, subagentId: string) => void;
  onStopSubagent: (subagentId: string) => void;
}) {
  if (subagents.length === 0) return null;

  const active = subagents.filter((sub) => isSubagentActive(sub));
  const finished = subagents.filter((sub) => !isSubagentActive(sub));

  const renderRow = (sub: SubagentInfo) => (
    <SubagentItemRow
      key={sub.id}
      parentSessionId={session.id}
      sub={sub}
      isStopping={Boolean(stoppingIds[sub.id])}
      onOpenSubagent={onOpenSubagent}
      onStopSubagent={onStopSubagent}
    />
  );

  if (active.length === 0) {
    return (
      <section
        className="subagents-card subagents-card--collapsed"
        aria-label="Completed subagents"
      >
        <button
          type="button"
          className="subagents-fold-btn"
          aria-expanded={idleExpanded}
          onClick={onToggleIdleExpanded}
        >
          <span className="subagents-fold-title">
            Subagents · {finished.length} completed {idleExpanded ? "▾" : "▸"}
          </span>
          <span className="subagents-fold-hint">
            {idleExpanded ? "Collapse" : "Expand"}
          </span>
        </button>

        {idleExpanded && (
          <div className="subagents-list">{finished.map(renderRow)}</div>
        )}
      </section>
    );
  }

  const hasWaitingPerm = active.some(
    (sub) =>
      Boolean(sub.hasPendingPermission) || sub.status === "waiting_permission"
  );
  const headingText = session.waitingSubagents
    ? "Waiting for subagents"
    : "Running subagents";

  return (
    <section
      className="subagents-card subagents-card--active"
      aria-label={headingText}
    >
      <div className="subagents-card-head">
        <span className="subagents-card-title-wrap">
          <span
            className={`subagent-dot ${
              hasWaitingPerm
                ? "subagent-dot--waiting_permission"
                : "subagent-dot--running"
            }`}
            aria-hidden="true"
          />
          <span className="subagents-card-title">{headingText}</span>
        </span>
        <span
          className={`subagents-count-pill ${
            hasWaitingPerm
              ? "subagents-count-pill--warn"
              : "subagents-count-pill--run"
          }`}
        >
          {active.length} running
        </span>
      </div>

      <div className="subagents-list">{active.map(renderRow)}</div>

      {finished.length > 0 && (
        <div className="subagents-finished-wrap">
          <button
            type="button"
            className="subagents-fold-btn subagents-fold-btn--sub"
            aria-expanded={finishedExpanded}
            onClick={onToggleFinishedExpanded}
          >
            <span>
              Completed ({finished.length}) {finishedExpanded ? "▾" : "▸"}
            </span>
          </button>
          {finishedExpanded && (
            <div className="subagents-list">{finished.map(renderRow)}</div>
          )}
        </div>
      )}
    </section>
  );
}

export function SessionDetail({
  session,
  sessions,
  labels,
  groups,
  projects,
  pendingPermissions,
  streamingTurn,
  streamingTurns,
  availableModels,
  defaultModelId,
  modelsCatalog,
  refreshingModels = false,
  onRefreshModels,
  sessionError,
  refreshSignal,
  autoApprove,
  workflowRuns,
  workflowTemplates,
  editors,
  extensionsSummary,
  pendingCreateError,
  onClearPendingCreateError,
  onMarkBranchSubmitting,
  onAutoApproveUpdated,
  onSessionPatched,
  onLabelUpserted,
  onMetadataUpdated,
  onSessionDeleted,
  onSelectSession,
  onOpenSubSession,
  onOpenSubagent,
  onOpenWorkflowRun,
  onOpenRunWorkflow,
  onBack,
  onClearSessionError,
}: SessionDetailProps) {
  const [tab, setTab] = useState<DetailTab>("chat");
  const [fileOpenTarget, setFileOpenTarget] = useState<{
    path: string | null;
    line?: number | null;
    endLine?: number | null;
    seq: number;
  }>({ path: null, seq: 0 });
  const [filesBadge, setFilesBadge] = useState<{
    fileCount: number;
    hasDirtyOrComments: boolean;
  }>({ fileCount: 0, hasDirtyOrComments: false });

  const openFileInSplit = useCallback(
    (path: string, line?: number, endLine?: number) => {
      setFileOpenTarget((prev) => ({
        path,
        line: line ?? null,
        endLine: endLine ?? null,
        seq: prev.seq + 1,
      }));
      setTab("files");
    },
    []
  );

  const handleSendFilePanelPrompt = useCallback(
    async (reviewPrompt: string) => {
      const trimmed = reviewPrompt.trim();
      if (!trimmed) return;
      try {
        await sendSessionPrompt(session.id, { prompt: trimmed });
        setTab("chat");
      } catch (err) {
        setLocalError(formatApiError(err, "Failed to send review prompt."));
      }
    },
    [session.id]
  );
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const [hasMore, setHasMore] = useState(false);
  const [nextBeforeStep, setNextBeforeStep] = useState<number | null>(null);
  const [loadingMessages, setLoadingMessages] = useState(true);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [localError, setLocalError] = useState<string | null>(null);
  const [subagentWarning, setSubagentWarning] = useState<string | null>(null);
  const [stoppingSubagentIds, setStoppingSubagentIds] = useState<
    Record<string, boolean>
  >({});
  const [idleSubagentsExpanded, setIdleSubagentsExpanded] = useState(false);
  const [finishedSubagentsExpanded, setFinishedSubagentsExpanded] =
    useState(false);

  const [draft, setDraft] = useState("");
  const [attachDraft, setAttachDraft] = useState<WorkflowAttachDraft | null>(
    null
  );
  const [attachMenuOpen, setAttachMenuOpen] = useState(false);
  const [composerMenuOpen, setComposerMenuOpen] = useState(false);
  const [attachEditorSeq, setAttachEditorSeq] = useState(0);
  const [composerAttItems, setComposerAttItems] = useState<
    ComposerAttachmentItem[]
  >([]);
  const [lightboxImage, setLightboxImage] = useState<{
    src: string;
    name: string;
  } | null>(null);
  const [branchAttItems, setBranchAttItems] = useState<ComposerAttachmentItem[]>([]);
  const [selectedAgent, setSelectedAgent] = useState<AgentType>(session.agentType);
  const [selectedModel, setSelectedModel] = useState<string>("");
  const [sending, setSending] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [replySuggestions, setReplySuggestions] = useState<
    import("../types").ReplySuggestionResult | null
  >(null);
  const [dismissedSuggestionKeys, setDismissedSuggestionKeys] = useState<
    Record<string, string>
  >({});
  const [decidingPermIds, setDecidingPermIds] = useState<Record<string, boolean>>({});
  const [questionDrafts, setQuestionDrafts] = useState<
    Record<string, QuestionWizardDraft>
  >({});
  const voice = useVoiceRuntime();
  const messagesRef = useRef<ChatMessage[]>([]);
  const draftRef = useRef("");
  const pendingPermissionsRef = useRef<PendingPermissionInfo[]>([]);
  const questionDraftsRef = useRef<Record<string, QuestionWizardDraft>>({});
  const handleSendRef = useRef<(overridePrompt?: string) => Promise<void>>(async () => {});
  const handleDecidePermRef = useRef<
    (permId: string, allow: boolean, opts?: { reason?: string; answers?: AskQuestionAnswer[] }) => Promise<void>
  >(async () => {});
  messagesRef.current = messages;
  draftRef.current = draft;
  pendingPermissionsRef.current = pendingPermissions;
  questionDraftsRef.current = questionDrafts;
  const [togglingAutoApprove, setTogglingAutoApprove] = useState(false);
  const [workflowActionBusy, setWorkflowActionBusy] = useState(false);

  const [agentSheetOpen, setAgentSheetOpen] = useState(false);
  const [modelSheetOpen, setModelSheetOpen] = useState(false);
  const [skillSheetOpen, setSkillSheetOpen] = useState(false);
  const [skills, setSkills] = useState<SkillInfo[]>([]);
  const skillsReqSeqRef = useRef(0);
  const [loadingSkills, setLoadingSkills] = useState(false);
  const [skillsError, setSkillsError] = useState<string | null>(null);
  const [skillSearch, setSkillSearch] = useState("");
  const [skillModelHint, setSkillModelHint] = useState<SkillModelHint | null>(null);
  const [dismissedSubagentPrompt, setDismissedSubagentPrompt] = useState<string | null>(null);
  const [slashQuery, setSlashQuery] = useState<ActiveFileMentionQuery | null>(null);
  const [inlineSkillIndex, setInlineSkillIndex] = useState(0);
  const [atSelectedIndex, setAtSelectedIndex] = useState(0);
  const skillsLoadedWsRef = useRef<string | null>(null);

  const [actionsSheetOpen, setActionsSheetOpen] = useState(false);
  const [sheetFocusSection, setSheetFocusSection] =
    useState<SheetFocusSection>("overview");
  const [actionBusy, setActionBusy] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const [actionNotice, setActionNotice] = useState<string | null>(null);
  const [renameDraft, setRenameDraft] = useState(session.title);
  const [quickLabelOpen, setQuickLabelOpen] = useState(false);
  const [quickLabelName, setQuickLabelName] = useState("");
  const [quickLabelColor, setQuickLabelColor] = useState<LabelColor | null>(null);
  const [parentPickerOpen, setParentPickerOpen] = useState(false);
  const [parentSearch, setParentSearch] = useState("");
  const [deleteConfirmOpen, setDeleteConfirmOpen] = useState(false);

  const [branchTargetMsg, setBranchTargetMsg] = useState<ChatMessage | null>(
    null
  );
  const [branchModel, setBranchModel] = useState("");
  const [branchPrompt, setBranchPrompt] = useState("");
  const [branchSubmitting, setBranchSubmitting] = useState(false);
  const [branchError, setBranchError] = useState<string | null>(null);

  const chatEndRef = useRef<HTMLDivElement | null>(null);
  const chatScrollRef = useRef<HTMLDivElement | null>(null);
  const loadOlderSentinelRef = useRef<HTMLDivElement | null>(null);
  const prependScrollAnchorRef = useRef<{
    scrollHeight: number;
    scrollTop: number;
  } | null>(null);
  const loadingOlderRef = useRef(false);
  const loadOlderCooldownRef = useRef(0);
  const loadOlderBlockedByErrorRef = useRef(false);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const branchTextareaRef = useRef<HTMLTextAreaElement | null>(null);
  const composerFileInputRef = useRef<HTMLInputElement | null>(null);
  const branchFileInputRef = useRef<HTMLInputElement | null>(null);
  const loadGenRef = useRef(0);
  const renameComposingRef = useRef(false);
  const quickLabelComposingRef = useRef(false);
  const branchComposingRef = useRef(false);
  const lifecycleSectionRef = useRef<HTMLDivElement | null>(null);
  const labelsSectionRef = useRef<HTMLDivElement | null>(null);
  const groupSectionRef = useRef<HTMLDivElement | null>(null);
  const hierarchySectionRef = useRef<HTMLDivElement | null>(null);
  const projectSectionRef = useRef<HTMLDivElement | null>(null);
  const deleteSectionRef = useRef<HTMLDivElement | null>(null);

  const targetAgent = selectedAgent;
  const isHandoffTarget = targetAgent !== session.agentType;
  const canSendPrompt =
    isPromptCapableAgent(session.agentType) &&
    session.workspacePath.trim().length > 0;
  const isModelLocked = isModelReadOnlyAgent(targetAgent);
  const targetAgentName = agentDisplayName(targetAgent);
  const targetSupportsImages = supportsImagesForAgent(targetAgent);

  const isRunning = Boolean(streamingTurn) || session.status === "running";

  const composerAtt = useComposerAttachments({
    items: composerAttItems,
    onChange: setComposerAttItems,
    uploadAttachment,
    deleteAttachment,
    onError: (msg) => setLocalError(msg),
  });
  const branchAtt = useComposerAttachments({
    items: branchAttItems,
    onChange: setBranchAttItems,
    uploadAttachment,
    deleteAttachment,
    onError: (msg) => setBranchError(msg),
  });

  const composerMention = useFileMentionPicker({
    sessionId: session.id,
    enabled: canSendPrompt,
    onError: (msg) => setLocalError(msg),
  });
  const branchMention = useFileMentionPicker({
    sessionId: session.id,
    enabled: branchTargetMsg !== null,
    onError: (msg) => setBranchError(msg),
  });

  // Reset attachment drafts when switching sessions (best-effort draft cleanup).
  const prevSessionIdRef = useRef(session.id);
  useEffect(() => {
    if (prevSessionIdRef.current === session.id) return;
    prevSessionIdRef.current = session.id;
    composerAtt.clearAttachments({ deleteDrafts: true });
    branchAtt.clearAttachments({ deleteDrafts: true });
    setComposerAttItems([]);
    setBranchAttItems([]);
    setDraft("");
    setBranchPrompt("");
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [session.id]);

  const loadLatestMessages = useCallback(async () => {
    const gen = ++loadGenRef.current;
    setLoadingMessages(true);
    try {
      const res = await getSessionMessages(session.id, { limit: 30 });
      if (gen !== loadGenRef.current) return;
      setMessages(res.messages);
      setHasMore(res.hasMore);
      setNextBeforeStep(res.nextBeforeStep);
      setReplySuggestions(res.replySuggestions ?? null);
    } catch (err) {
      if (gen !== loadGenRef.current) return;
      setLocalError(
        err instanceof Error ? err.message : "Failed to load message history."
      );
    } finally {
      if (gen === loadGenRef.current) {
        setLoadingMessages(false);
      }
    }
  }, [session.id]);

  useEffect(() => {
    setMessages([]);
    setHasMore(false);
    setNextBeforeStep(null);
    setReplySuggestions(null);
    setLocalError(null);
    setSubagentWarning(null);
    setStoppingSubagentIds({});
    setIdleSubagentsExpanded(false);
    setFinishedSubagentsExpanded(false);
    setTab("chat");
    setFileOpenTarget({ path: null, seq: 0 });
    setFilesBadge({ fileCount: 0, hasDirtyOrComments: false });
    setSelectedAgent(session.agentType);
    setSelectedModel(session.model || "");
    setAgentSheetOpen(false);
    void loadLatestMessages();
    return () => {
      loadGenRef.current += 1;
    };
  }, [session.id, loadLatestMessages]);

  useEffect(() => {
    setSelectedAgent(session.agentType);
  }, [session.id, session.agentType]);

  useEffect(() => {
    if (refreshSignal > 0) {
      void loadLatestMessages();
    }
  }, [refreshSignal, loadLatestMessages]);

  const activeWorkflow = useMemo(
    () => getActiveWorkflowForSession(workflowRuns, session.id),
    [workflowRuns, session.id]
  );
  const workflowLocked = useMemo(
    () => isSessionLockedByWorkflow(workflowRuns, session.id),
    [workflowRuns, session.id]
  );
  const hasActiveWorkflow = Boolean(activeWorkflow);

  useEffect(() => {
    if (activeWorkflow) {
      setAttachDraft(null);
      setAttachMenuOpen(false);
      setComposerMenuOpen(false);
    }
  }, [activeWorkflow]);

  const streamingWatchKey = streamingTurnWatchKey(streamingTurn);

  useEffect(() => {
    if (tab !== "chat") return;
    chatEndRef.current?.scrollIntoView({ behavior: "smooth", block: "end" });
  }, [
    tab,
    messages.length,
    streamingWatchKey,
    pendingPermissions.length,
    activeWorkflow?.status,
    activeWorkflow?.currentStepIndex,
  ]);

  useEffect(() => {
    const activeIds = new Set(pendingPermissions.map((p) => p.id));
    setQuestionDrafts((prev) => {
      const keys = Object.keys(prev);
      if (keys.every((id) => activeIds.has(id))) {
        return prev;
      }
      const next: Record<string, QuestionWizardDraft> = {};
      for (const id of keys) {
        if (activeIds.has(id)) {
          next[id] = prev[id];
        }
      }
      return next;
    });
  }, [pendingPermissions]);

  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 140)}px`;
  }, [draft]);

  useEffect(() => {
    if (branchTargetMsg && pendingCreateError) {
      setBranchSubmitting(false);
      onMarkBranchSubmitting(false);
    }
  }, [branchTargetMsg, pendingCreateError, onMarkBranchSubmitting]);

  useEffect(() => {
    if (branchModel && !availableModels.some((m) => m.id === branchModel)) {
      setBranchModel("");
    }
  }, [branchModel, availableModels]);

  useEffect(() => {
    if (!actionsSheetOpen) return;
    const targetRef =
      sheetFocusSection === "lifecycle"
        ? lifecycleSectionRef
        : sheetFocusSection === "labels"
          ? labelsSectionRef
          : sheetFocusSection === "group"
            ? groupSectionRef
            : sheetFocusSection === "hierarchy"
              ? hierarchySectionRef
              : sheetFocusSection === "project"
                ? projectSectionRef
                : sheetFocusSection === "delete"
                  ? deleteSectionRef
                  : null;
    if (!targetRef?.current) return;
    const timer = window.setTimeout(() => {
      targetRef.current?.scrollIntoView({ behavior: "smooth", block: "start" });
    }, 60);
    return () => window.clearTimeout(timer);
  }, [actionsSheetOpen, sheetFocusSection]);

  const labelsById = useMemo(() => {
    const map = new Map<string, SessionLabel>();
    for (const lbl of labels) {
      if (lbl.id) map.set(lbl.id, lbl);
    }
    return map;
  }, [labels]);

  const sessionLabels = useMemo(
    () => resolveSessionLabels(session.labelIds, labelsById),
    [session.labelIds, labelsById]
  );

  const contextUsage = useMemo(
    () => resolveSessionContextUsage(session, messages),
    [session, messages]
  );

  const sessionsById = useMemo(() => {
    const map = new Map<string, Session>();
    for (const s of sessions) {
      if (s.id) map.set(s.id, s);
    }
    return map;
  }, [sessions]);

  const workflowStepSessionId = useMemo(() => {
    const sid = activeWorkflow?.currentSessionId?.trim() ?? "";
    if (!sid || sid === session.id || !sessionsById.has(sid)) {
      return null;
    }
    return sid;
  }, [activeWorkflow, session.id, sessionsById]);

  const rootSession = useMemo(
    () => resolveRootSession(sessionsById, session),
    [sessionsById, session]
  );

  const isSubSession = rootSession.id !== session.id;

  const parentSession = useMemo(() => {
    const pid = session.parentSessionId.trim();
    return pid ? (sessionsById.get(pid) ?? null) : null;
  }, [session.parentSessionId, sessionsById]);

  const childSessions = useMemo(() => {
    return sessions
      .filter((s) => s.id !== session.id && s.parentSessionId.trim() === session.id)
      .sort((a, b) => b.updatedAt - a.updatedAt || a.id.localeCompare(b.id));
  }, [sessions, session.id]);

  const parentCandidates = useMemo(() => {
    if (session.parentSessionId.trim().length > 0 || childSessions.length > 0) {
      return [];
    }
    return sessions
      .filter((s) => s.id !== session.id && s.parentSessionId.trim() === "")
      .sort((a, b) => b.updatedAt - a.updatedAt || a.id.localeCompare(b.id));
  }, [sessions, session.id, session.parentSessionId, childSessions.length]);

  const filteredParentCandidates = useMemo(() => {
    if (!parentSearch.trim()) return parentCandidates;
    return parentCandidates.filter((cand) =>
      matchesSearchQuery(parentSearch, [
        sessionDisplayTitle(cand),
        cand.projectName,
        cand.workspacePath,
        cand.id,
      ])
    );
  }, [parentCandidates, parentSearch]);

  const eligibleGroups = useMemo(
    () => groupsForSession(rootSession, groups, projects),
    [rootSession, groups, projects]
  );

  const effectiveGroup = useMemo(() => {
    const gid = rootSession.groupId.trim();
    if (!gid) return null;
    return (
      eligibleGroups.find((g) => g.id === gid) ??
      groups.find((g) => g.id === gid) ??
      null
    );
  }, [rootSession.groupId, eligibleGroups, groups]);

  const canBranchFromSession =
    !session.isMultiAgent &&
    canBranchOrCreateSubSession(session.agentType) &&
    session.workspacePath.trim().length > 0 &&
    !session.workspacePath.includes("\0");
  const canCreateSubSession =
    canBranchOrCreateSubSession(rootSession.agentType) &&
    (rootSession.workspacePath.trim().length > 0 ||
      session.workspacePath.trim().length > 0);

  const branchSourceId = session.branchOrigin?.sourceSessionId?.trim() ?? "";
  const branchSourceSession = branchSourceId
    ? (sessionsById.get(branchSourceId) ?? null)
    : null;
  const branchDisplayedError =
    branchError ?? (branchTargetMsg ? pendingCreateError : null);

  const pinned = isSessionPinned(session);
  const isBusyActive =
    isRunning ||
    pendingPermissions.length > 0 ||
    hasActiveSubagent(session) ||
    Boolean(session.waitingSubagents);
  const renameTrimmed = renameDraft.trim();
  const renameCharCount = countUnicodeChars(renameTrimmed);
  const renameTooLong = renameCharCount > MAX_SESSION_TITLE_CHARS;
  const quickLabelTrimmed = quickLabelName.trim();
  const quickLabelCharCount = countUnicodeChars(quickLabelTrimmed);
  const quickLabelTooLong = quickLabelCharCount > MAX_LABEL_NAME_CHARS;

  const openActionsSheet = (focus: SheetFocusSection = "overview") => {
    setSheetFocusSection(focus);
    setActionError(null);
    setActionNotice(null);
    setRenameDraft(session.title);
    setQuickLabelOpen(false);
    setQuickLabelName("");
    setQuickLabelColor(null);
    setParentPickerOpen(false);
    setParentSearch("");
    setDeleteConfirmOpen(false);
    renameComposingRef.current = false;
    quickLabelComposingRef.current = false;
    setActionsSheetOpen(true);
  };

  const openBranchSheet = (msg: ChatMessage) => {
    const candidateModel = (selectedModel || session.model || "").trim();
    const initialBranchModel =
      session.agentType === "antigravity" &&
      candidateModel.length > 0 &&
      availableModels.some((m) => m.id === candidateModel)
        ? candidateModel
        : "";
    setBranchTargetMsg(msg);
    setBranchModel(initialBranchModel);
    setBranchPrompt("");
    setBranchError(null);
    setBranchSubmitting(false);
    branchAtt.clearAttachments({ deleteDrafts: true });
    setBranchAttItems([]);
    branchMention.dismiss();
    onClearPendingCreateError();
    branchComposingRef.current = false;
  };

  const closeBranchSheet = () => {
    if (branchSubmitting) return;
    onMarkBranchSubmitting(false);
    onClearPendingCreateError();
    branchAtt.clearAttachments({ deleteDrafts: true });
    setBranchAttItems([]);
    branchMention.dismiss();
    setBranchTargetMsg(null);
  };

  const handleSubmitBranch = async () => {
    if (!branchTargetMsg || branchSubmitting) return;
    const trimmedPrompt = branchPrompt.trim();
    const readyBranchAttachments = branchAtt.readyAttachments;
    if (!trimmedPrompt && readyBranchAttachments.length === 0) {
      setBranchError("Please enter a prompt or attach a file for the new branch.");
      return;
    }
    if (branchAttItems.some((i) => i.status !== "ready")) {
      setBranchError("Please wait for uploads to finish or remove failed files.");
      return;
    }

    const effectiveBranchModel =
      branchModel && availableModels.some((m) => m.id === branchModel)
        ? branchModel
        : undefined;

    setBranchSubmitting(true);
    setBranchError(null);
    onClearPendingCreateError();
    onMarkBranchSubmitting(true);
    try {
      await createSession({
        workspacePath: session.workspacePath,
        prompt: trimmedPrompt,
        model: effectiveBranchModel,
        branchFromSessionId: session.id,
        branchFromStepIndex: branchTargetMsg.stepIndex,
        attachments:
          readyBranchAttachments.length > 0 ? readyBranchAttachments : undefined,
      });
      // Bound server-side — clear chips without deleting drafts.
      branchAtt.clearAttachments();
      setBranchAttItems([]);
    } catch (err) {
      setBranchSubmitting(false);
      onMarkBranchSubmitting(false);
      setBranchError(formatApiError(err, "Failed to branch conversation."));
    }
  };

  const handleBranchPromptKeyDown = (
    e: KeyboardEvent<HTMLTextAreaElement>
  ) => {
    if (!(e.metaKey || e.ctrlKey) || e.key !== "Enter") return;
    if (
      e.nativeEvent.isComposing ||
      e.keyCode === 229 ||
      branchComposingRef.current
    ) {
      return;
    }
    e.preventDefault();
    void handleSubmitBranch();
  };

  const handleTogglePin = async (fromSheet: boolean) => {
    if (actionBusy) return;
    setActionBusy(true);
    if (fromSheet) {
      setActionError(null);
      setActionNotice(null);
    } else {
      setLocalError(null);
    }
    try {
      const updated = await pinSession(session.id, !pinned);
      onSessionPatched(updated);
      await onMetadataUpdated();
    } catch (err) {
      const msg = formatApiError(err, "Failed to update pin state.");
      if (fromSheet) {
        setActionError(msg);
      } else {
        setLocalError(msg);
      }
    } finally {
      setActionBusy(false);
    }
  };

  const handleSaveTitle = async (overrideTitle?: string) => {
    if (actionBusy) return;
    const nextTitle = overrideTitle !== undefined ? overrideTitle : renameDraft;
    const trimmed = nextTitle.trim();
    if (countUnicodeChars(trimmed) > MAX_SESSION_TITLE_CHARS) {
      setActionError(
        `Session title must be at most ${MAX_SESSION_TITLE_CHARS} characters.`
      );
      return;
    }
    setActionBusy(true);
    setActionError(null);
    setActionNotice(null);
    try {
      const updated = await renameSession(session.id, trimmed);
      onSessionPatched(updated);
      setRenameDraft(updated.title);
      setActionNotice(
        trimmed.length === 0
          ? "Restored original session title."
          : "Session title saved."
      );
      await onMetadataUpdated();
    } catch (err) {
      setActionError(formatApiError(err, "Failed to rename session."));
    } finally {
      setActionBusy(false);
    }
  };

  const handleSelectLifecycle = async (nextState: SessionLifecycleState | "") => {
    if (actionBusy) return;
    setActionBusy(true);
    setActionError(null);
    setActionNotice(null);
    try {
      const updated = await setSessionLifecycle(session.id, nextState);
      onSessionPatched(updated);
      await onMetadataUpdated();
    } catch (err) {
      setActionError(formatApiError(err, "Failed to update session lifecycle."));
    } finally {
      setActionBusy(false);
    }
  };

  const handleToggleLabel = async (labelId: string) => {
    if (actionBusy) return;
    const currentIds = session.labelIds;
    const hasLabel = currentIds.includes(labelId);
    const nextIds = hasLabel
      ? currentIds.filter((id) => id !== labelId)
      : [...currentIds, labelId];

    if (!hasLabel && nextIds.length > MAX_LABELS_PER_SESSION) {
      setActionError(
        `Each session can have at most ${MAX_LABELS_PER_SESSION} labels.`
      );
      return;
    }

    setActionBusy(true);
    setActionError(null);
    setActionNotice(null);
    try {
      const updated = await setSessionLabels(session.id, nextIds);
      onSessionPatched(updated);
      await onMetadataUpdated();
    } catch (err) {
      setActionError(formatApiError(err, "Failed to update session labels."));
    } finally {
      setActionBusy(false);
    }
  };

  const handleQuickCreateLabel = async () => {
    if (actionBusy) return;
    const trimmed = quickLabelName.trim();
    if (!trimmed) {
      setActionError("Please enter a name for the new label.");
      return;
    }
    if (countUnicodeChars(trimmed) > MAX_LABEL_NAME_CHARS) {
      setActionError(`Label name must be at most ${MAX_LABEL_NAME_CHARS} characters.`);
      return;
    }

    setActionBusy(true);
    setActionError(null);
    setActionNotice(null);

    let created: SessionLabel;
    try {
      created = await createLabel({
        name: trimmed,
        color: quickLabelColor ?? undefined,
      });
    } catch (err) {
      setActionError(formatApiError(err, "Failed to create label."));
      setActionBusy(false);
      return;
    }

    onLabelUpserted(created);
    setQuickLabelName("");
    setQuickLabelColor(null);
    setQuickLabelOpen(false);

    try {
      if (
        !session.labelIds.includes(created.id) &&
        session.labelIds.length < MAX_LABELS_PER_SESSION
      ) {
        const updated = await setSessionLabels(session.id, [
          ...session.labelIds,
          created.id,
        ]);
        onSessionPatched(updated);
        setActionNotice(`Created and applied label "${created.name}".`);
      } else {
        setActionNotice(
          `Created label "${created.name}" (session already has ${MAX_LABELS_PER_SESSION} labels).`
        );
      }
    } catch (err) {
      const reason = formatApiError(err, "Could not auto-apply label to session.");
      setActionError(
        `Created label "${created.name}", but could not apply it to the session: ${reason}`
      );
    } finally {
      try {
        await onMetadataUpdated();
      } finally {
        setActionBusy(false);
      }
    }
  };

  const handleMoveProject = async (proj: Project) => {
    if (actionBusy) return;
    setActionBusy(true);
    setActionError(null);
    setActionNotice(null);
    try {
      const updated = await moveSessionProject(session.id, {
        projectId: proj.id || undefined,
        workspacePath: proj.path,
      });
      onSessionPatched(updated);
      setActionNotice(`Moved session to project "${updated.projectName}".`);
      await onMetadataUpdated();
    } catch (err) {
      setActionError(formatApiError(err, "Failed to move session to project."));
    } finally {
      setActionBusy(false);
    }
  };

  const handleSelectGroup = async (groupId: string) => {
    if (actionBusy) return;
    setActionBusy(true);
    setActionError(null);
    setActionNotice(null);
    try {
      const updated = await setSessionGroup(session.id, groupId);
      onSessionPatched(updated);
      if (!groupId) {
        setActionNotice("Removed session from group.");
      } else {
        const picked = groups.find((g) => g.id === groupId);
        setActionNotice(
          picked ? `Added to group "${picked.name}".` : "Updated session group."
        );
      }
      await onMetadataUpdated();
    } catch (err) {
      setActionError(formatApiError(err, "Failed to update session group."));
    } finally {
      setActionBusy(false);
    }
  };

  const handleSetParent = async (parentSessionId: string) => {
    if (actionBusy) return;
    setActionBusy(true);
    setActionError(null);
    setActionNotice(null);
    try {
      const updated = await setSessionParent(session.id, parentSessionId);
      onSessionPatched(updated);
      setParentPickerOpen(false);
      setParentSearch("");
      if (!parentSessionId) {
        setActionNotice("Detached as standalone session.");
      } else {
        const pickedParent = sessionsById.get(parentSessionId);
        setActionNotice(
          pickedParent
            ? `Linked as sub-session of "${sessionDisplayTitle(pickedParent)}".`
            : "Linked to parent session."
        );
      }
      await onMetadataUpdated();
    } catch (err) {
      setActionError(formatApiError(err, "Failed to update parent session."));
    } finally {
      setActionBusy(false);
    }
  };

  const handleConfirmDeleteSession = async () => {
    if (actionBusy) return;
    setActionBusy(true);
    setActionError(null);
    setActionNotice(null);
    try {
      await deleteSession(session.id);
      setActionsSheetOpen(false);
      await onSessionDeleted(session.id);
    } catch (err) {
      setActionError(formatApiError(err, "Failed to delete session."));
    } finally {
      setActionBusy(false);
    }
  };

  const handleRenameKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key !== "Enter") return;
    if (
      e.nativeEvent.isComposing ||
      e.keyCode === 229 ||
      renameComposingRef.current
    ) {
      return;
    }
    e.preventDefault();
    void handleSaveTitle();
  };

  const handleQuickLabelKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key !== "Enter") return;
    if (
      e.nativeEvent.isComposing ||
      e.keyCode === 229 ||
      quickLabelComposingRef.current
    ) {
      return;
    }
    e.preventDefault();
    void handleQuickCreateLabel();
  };

  const handleLoadOlder = useCallback(async () => {
    if (!hasMore || nextBeforeStep === null || loadingOlderRef.current) return;
    const now = Date.now();
    if (now < loadOlderCooldownRef.current) return;
    const gen = loadGenRef.current;
    loadingOlderRef.current = true;
    loadOlderBlockedByErrorRef.current = false;
    setLoadingOlder(true);
    setLocalError(null);
    try {
      const res = await getSessionMessages(session.id, {
        limit: 30,
        beforeStep: nextBeforeStep,
      });
      if (gen !== loadGenRef.current) return;
      const el = chatScrollRef.current;
      if (el && el.scrollHeight > el.clientHeight) {
        prependScrollAnchorRef.current = {
          scrollHeight: el.scrollHeight,
          scrollTop: el.scrollTop,
        };
      }
      setMessages((prev) => mergeMessages(res.messages, prev));
      setHasMore(res.hasMore);
      setNextBeforeStep(res.nextBeforeStep);
      loadOlderCooldownRef.current = Date.now() + 180;
    } catch (err) {
      if (gen !== loadGenRef.current) return;
      loadOlderBlockedByErrorRef.current = true;
      setLocalError(
        err instanceof Error ? err.message : "Failed to load older messages."
      );
    } finally {
      loadingOlderRef.current = false;
      if (gen === loadGenRef.current) {
        setLoadingOlder(false);
      }
    }
  }, [hasMore, nextBeforeStep, session.id]);

  useLayoutEffect(() => {
    const anchor = prependScrollAnchorRef.current;
    const el = chatScrollRef.current;
    if (!anchor || !el) return;
    const delta = el.scrollHeight - anchor.scrollHeight;
    if (delta > 0) {
      el.scrollTop = anchor.scrollTop + delta;
    }
    prependScrollAnchorRef.current = null;
  }, [messages]);

  useEffect(() => {
    loadOlderBlockedByErrorRef.current = false;
    loadOlderCooldownRef.current = 0;
    prependScrollAnchorRef.current = null;
    loadingOlderRef.current = false;
  }, [session.id]);

  useEffect(() => {
    if (tab !== "chat" || !hasMore || nextBeforeStep === null || loadingMessages) {
      return;
    }
    const scroller = chatScrollRef.current;
    if (!scroller) return;

    const triggerIfNeeded = () => {
      if (loadingOlderRef.current || loadOlderBlockedByErrorRef.current) return;
      if (
        shouldAutoLoadOlder(
          scroller.scrollTop,
          scroller.scrollHeight,
          scroller.clientHeight,
          220
        )
      ) {
        void handleLoadOlder();
      }
    };

    scroller.addEventListener("scroll", triggerIfNeeded, { passive: true });

    let observer: IntersectionObserver | null = null;
    const sentinel = loadOlderSentinelRef.current;
    if (sentinel && typeof IntersectionObserver !== "undefined") {
      observer = new IntersectionObserver(
        (entries) => {
          if (entries.some((entry) => entry.isIntersecting)) {
            triggerIfNeeded();
          }
        },
        {
          root: scroller,
          rootMargin: "220px 0px 0px 0px",
          threshold: 0,
        }
      );
      observer.observe(sentinel);
    }

    return () => {
      scroller.removeEventListener("scroll", triggerIfNeeded);
      observer?.disconnect();
    };
  }, [tab, hasMore, nextBeforeStep, loadingMessages, handleLoadOlder]);

  const ensureInlineSkillsLoaded = useCallback(async () => {
    const ws = session.workspacePath;
    if (skillsLoadedWsRef.current === ws) return;
    const reqSeq = ++skillsReqSeqRef.current;
    skillsLoadedWsRef.current = ws;
    setLoadingSkills(true);
    setSkillsError(null);
    try {
      const res = await getSkills(ws);
      if (skillsReqSeqRef.current !== reqSeq) return;
      setSkills(res.skills);
    } catch (err) {
      if (skillsReqSeqRef.current !== reqSeq) return;
      skillsLoadedWsRef.current = null;
      setSkillsError(
        err instanceof Error ? err.message : "Failed to load skills."
      );
    } finally {
      if (skillsReqSeqRef.current === reqSeq) {
        setLoadingSkills(false);
      }
    }
  }, [session.workspacePath]);

  const inlineFilteredSkills = useMemo(() => {
    if (!slashQuery) return [];
    const q = slashQuery.query.trim().toLowerCase();
    if (!q) return skills.slice(0, 20);
    return skills
      .filter(
        (s) =>
          s.name.toLowerCase().includes(q) ||
          s.description.toLowerCase().includes(q)
      )
      .slice(0, 20);
  }, [slashQuery, skills]);

  const composerSubagentMatches = useMemo(() => {
    const rawQuery = composerMention.query?.query ?? "";
    if (!composerMention.isOpen || rawQuery.includes("/")) return [];
    const scoped = getScopedSubagents(
      extensionsSummary?.subagents ?? [],
      session.workspacePath
    );
    const q = rawQuery.trim().toLowerCase();
    if (!q) return scoped.slice(0, 8);
    return scoped
      .filter(
        (sub) =>
          sub.handle.toLowerCase().includes(q) ||
          sub.name.toLowerCase().includes(q) ||
          (sub.description ?? "").toLowerCase().includes(q)
      )
      .slice(0, 8);
  }, [
    composerMention.isOpen,
    composerMention.query?.query,
    extensionsSummary,
    session.workspacePath,
  ]);

  useEffect(() => {
    setInlineSkillIndex(0);
  }, [slashQuery?.query]);

  useEffect(() => {
    setAtSelectedIndex(0);
  }, [composerMention.query?.query, composerMention.isOpen]);

  const syncComposerAutocomplete = useCallback(
    (text: string, cursorPos: number) => {
      const nextSlash = extractActiveSlashCommandQuery(text, cursorPos);
      if (nextSlash && !skillSheetOpen) {
        setSlashQuery(nextSlash);
        composerMention.dismiss();
        void ensureInlineSkillsLoaded();
        return;
      }
      setSlashQuery(null);
      composerMention.syncCursor(text, cursorPos);
    },
    [composerMention, ensureInlineSkillsLoaded, skillSheetOpen]
  );

  const syncComposerMention = useCallback(() => {
    const el = textareaRef.current;
    if (!el) return;
    syncComposerAutocomplete(draft, el.selectionStart ?? draft.length);
  }, [syncComposerAutocomplete, draft]);

  const applyInlineSkill = useCallback(
    (skill: SkillInfo) => {
      if (!slashQuery) return;
      const selection = applySlashSkillSelection(draft, slashQuery, skill.name);
      setSlashQuery(null);
      setDraft(selection.text);
      const hint = resolveSkillModelAutoApply({
        skill,
        overlays: extensionsSummary?.skillOverlays,
        currentAgent: targetAgent,
        currentModel: selectedModel,
        existingHint: skillModelHint,
      });
      if (hint) {
        setSelectedAgent(hint.appliedAgent);
        setSelectedModel(hint.appliedModel);
        setSkillModelHint(hint);
      }
      window.requestAnimationFrame(() => {
        const el = textareaRef.current;
        if (el) {
          el.focus();
          el.setSelectionRange(selection.cursor, selection.cursor);
        }
      });
    },
    [
      draft,
      extensionsSummary?.skillOverlays,
      selectedModel,
      skillModelHint,
      slashQuery,
      targetAgent,
    ]
  );

  const applyInlineSubagent = useCallback(
    (sub: CustomSubagent) => {
      const q = composerMention.query;
      if (!q) return;
      const selection = applySubagentMentionSelection(draft, q, sub.handle);
      composerMention.dismiss();
      setDismissedSubagentPrompt(null);
      setDraft(selection.text);
      window.requestAnimationFrame(() => {
        const el = textareaRef.current;
        if (el) {
          el.focus();
          el.setSelectionRange(selection.cursor, selection.cursor);
        }
      });
    },
    [composerMention, draft]
  );

  const syncBranchMention = useCallback(() => {
    const el = branchTextareaRef.current;
    if (!el) return;
    branchMention.syncCursor(branchPrompt, el.selectionStart ?? branchPrompt.length);
  }, [branchMention, branchPrompt]);

  const addComposerFilesForAgent = useCallback(
    async (files: File[]) => {
      if (files.length === 0) return;
      const { allowed, rejectedImageCount } = partitionDeviceFilesForAgent(
        targetAgent,
        files
      );
      if (rejectedImageCount > 0) {
        setLocalError(CLINE_IMAGE_UNSUPPORTED_MESSAGE);
      }
      if (allowed.length > 0) {
        await composerAtt.addDeviceFiles(allowed);
      }
    },
    [targetAgent, composerAtt]
  );

  const handleComposerFilesPicked = useCallback(
    async (fileList: FileList | null) => {
      if (!fileList || fileList.length === 0) return;
      await addComposerFilesForAgent(Array.from(fileList));
    },
    [addComposerFilesForAgent]
  );

  const handleBranchFilesPicked = useCallback(
    async (fileList: FileList | null) => {
      if (!fileList || fileList.length === 0) return;
      await branchAtt.addDeviceFiles(fileList);
    },
    [branchAtt]
  );

  const handleComposerPaste = useCallback(
    (e: React.ClipboardEvent) => {
      const files = extractClipboardFiles(e.clipboardData);
      if (files.length === 0) return;
      e.preventDefault();
      void addComposerFilesForAgent(files);
    },
    [addComposerFilesForAgent]
  );

  const handleBranchPaste = useCallback(
    (e: React.ClipboardEvent) => {
      const files = extractClipboardFiles(e.clipboardData);
      if (files.length === 0) return;
      e.preventDefault();
      void branchAtt.addDeviceFiles(files);
    },
    [branchAtt]
  );

  const handleComposerDragOver = useCallback(
    (e: React.DragEvent) => {
      if (!canSendPrompt) return;
      if (hasTransferFiles(e.dataTransfer)) {
        e.preventDefault();
        e.dataTransfer.dropEffect = "copy";
      }
    },
    [canSendPrompt]
  );

  const handleComposerDrop = useCallback(
    (e: React.DragEvent) => {
      if (!canSendPrompt) return;
      const files = Array.from(e.dataTransfer?.files ?? []);
      if (files.length === 0) return;
      e.preventDefault();
      void addComposerFilesForAgent(files);
    },
    [canSendPrompt, addComposerFilesForAgent]
  );

  const handleBranchDragOver = useCallback((e: React.DragEvent) => {
    if (hasTransferFiles(e.dataTransfer)) {
      e.preventDefault();
      e.dataTransfer.dropEffect = "copy";
    }
  }, []);

  const handleBranchDrop = useCallback(
    (e: React.DragEvent) => {
      const files = Array.from(e.dataTransfer?.files ?? []);
      if (files.length === 0) return;
      e.preventDefault();
      void branchAtt.addDeviceFiles(files);
    },
    [branchAtt]
  );

  const handleComposerKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
      if (slashQuery !== null) {
        const count = inlineFilteredSkills.length;
        if (e.key === "Escape") {
          e.preventDefault();
          setSlashQuery(null);
          return;
        }
        if (count > 0 && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
          e.preventDefault();
          const delta = e.key === "ArrowDown" ? 1 : -1;
          setInlineSkillIndex((prev) => (prev + delta + count) % count);
          return;
        }
        if (count > 0 && (e.key === "Enter" || e.key === "Tab")) {
          e.preventDefault();
          const picked =
            inlineFilteredSkills[Math.min(inlineSkillIndex, count - 1)];
          if (picked) applyInlineSkill(picked);
          return;
        }
      }

      if (composerMention.isOpen) {
        const subCount = composerSubagentMatches.length;
        const fileCount = composerMention.files.length;
        const total = subCount + fileCount;
        if (e.key === "Escape") {
          e.preventDefault();
          composerMention.dismiss();
          return;
        }
        if (total > 0 && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
          e.preventDefault();
          const delta = e.key === "ArrowDown" ? 1 : -1;
          setAtSelectedIndex((prev) => (prev + delta + total) % total);
          return;
        }
        if (total > 0 && (e.key === "Enter" || e.key === "Tab")) {
          e.preventDefault();
          const clamped = Math.min(atSelectedIndex, total - 1);
          if (clamped < subCount) {
            applyInlineSubagent(composerSubagentMatches[clamped]);
          } else {
            const file = composerMention.files[clamped - subCount];
            const q = composerMention.query;
            if (file && q) {
              const selection = applyFileMentionSelection(draft, q, file.relPath);
              composerMention.dismiss();
              composerAtt.addWorkspaceFile(file);
              setDraft(selection.text);
              window.requestAnimationFrame(() => {
                const el = textareaRef.current;
                if (el) {
                  el.focus();
                  el.setSelectionRange(selection.cursor, selection.cursor);
                }
              });
            }
          }
          return;
        }
      }
    },
    [
      applyInlineSkill,
      applyInlineSubagent,
      atSelectedIndex,
      composerAtt,
      composerMention,
      composerSubagentMatches,
      draft,
      inlineFilteredSkills,
      inlineSkillIndex,
      slashQuery,
    ]
  );

  const handleBranchKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
      handleBranchPromptKeyDown(e);
      if (e.defaultPrevented) return;
      if (branchMention.handleKeyDown(e.key)) {
        e.preventDefault();
        if (e.key === "Enter" || e.key === "Tab") {
          const selection = branchMention.confirmSelection(branchPrompt);
          if (selection) {
            branchMention.dismiss();
            branchAtt.addWorkspaceFile(selection.entry);
            setBranchPrompt(selection.text);
            window.requestAnimationFrame(() => {
              const el = branchTextareaRef.current;
              if (el) {
                el.focus();
                el.setSelectionRange(selection.cursor, selection.cursor);
              }
            });
          }
        }
      }
    },
    [branchMention, branchPrompt, branchAtt, handleBranchPromptKeyDown]
  );

  const insertComposerAtTrigger = useCallback(() => {
    const el = textareaRef.current;
    const pos = el?.selectionStart ?? draft.length;
    const nextText = `${draft.slice(0, pos)}@${draft.slice(pos)}`;
    setDraft(nextText);
    window.requestAnimationFrame(() => {
      const ta = textareaRef.current;
      if (ta) {
        ta.focus();
        ta.setSelectionRange(pos + 1, pos + 1);
        composerMention.syncCursor(nextText, pos + 1);
      }
    });
  }, [draft, composerMention]);

  const insertBranchAtTrigger = useCallback(() => {
    const el = branchTextareaRef.current;
    const pos = el?.selectionStart ?? branchPrompt.length;
    const nextText = `${branchPrompt.slice(0, pos)}@${branchPrompt.slice(pos)}`;
    setBranchPrompt(nextText);
    window.requestAnimationFrame(() => {
      const ta = branchTextareaRef.current;
      if (ta) {
        ta.focus();
        ta.setSelectionRange(pos + 1, pos + 1);
        branchMention.syncCursor(nextText, pos + 1);
      }
    });
  }, [branchPrompt, branchMention]);

  // Detaching a workflow draft best-effort deletes draft uploads referenced
  // only by that draft (never composer attachments or bound uploads).
  const handleAttachDraftChange = useCallback(
    (next: WorkflowAttachDraft | null) => {
      setAttachDraft((prev) => {
        if (prev && next === null) {
          const composerIds = new Set(
            composerAtt.readyAttachments
              .filter((att) => (att.kind ?? "").toLowerCase() === "upload")
              .map((att) => (att.id ?? "").trim())
          );
          const orphanIds = new Set<string>();
          for (const step of prev.steps ?? []) {
            for (const att of step.attachments ?? []) {
              const id = (att.id ?? "").trim();
              if (
                (att.kind ?? "").toLowerCase() === "upload" &&
                id &&
                !composerIds.has(id)
              ) {
                orphanIds.add(id);
              }
            }
          }
          for (const id of orphanIds) {
            void Promise.resolve(deleteAttachment(id)).catch(() => {});
          }
        }
        return next;
      });
    },
    [composerAtt.readyAttachments]
  );

  const openPreviewForAttachment = useCallback(
    (image: { src: string; name: string }) => {
      setLightboxImage(image);
    },
    []
  );

  const handleSend = async (
    overridePrompt?: string,
    overrideAttachDraft?: WorkflowAttachDraft
  ) => {
    const effectiveDraft = overridePrompt !== undefined ? overridePrompt : draft;
    const effectiveAttach =
      overrideAttachDraft !== undefined ? overrideAttachDraft : attachDraft;
    if (
      !canSubmitComposer({
        prompt: effectiveDraft,
        attachDraft: effectiveAttach,
        sending,
        attachments: composerAttItems,
      }) ||
      !canSendPrompt ||
      workflowLocked
    ) {
      return;
    }

    const submitMode = resolveComposerSubmitMode({
      attachDraft: effectiveAttach,
      hasActiveWorkflow,
    });
    if (submitMode === "attach_conflict") {
      handleAttachDraftChange(null);
      setAttachMenuOpen(false);
      setLocalError("This session is attached to another workflow.");
      return;
    }

    if (submitMode === "attach" && effectiveAttach) {
      const built = buildAttachedWorkflowRunInput({
        draft: effectiveAttach,
        prompt: effectiveDraft,
        workspacePath: session.workspacePath,
        projectName: session.projectName,
        nodeId: session.nodeId,
        attachSessionId: session.id,
        defaultAgent: session.agentType,
        attachments: composerAtt.readyAttachments,
      });
      if (built.error || !built.input) {
        setLocalError(built.error ?? "Invalid workflow chain data.");
        return;
      }

      setSending(true);
      setLocalError(null);
      onClearSessionError();
      try {
        await startWorkflowRun(built.input);
        setAttachDraft(null);
        setAttachMenuOpen(false);
        setDraft("");
        // Composer attachments were bound to the run server-side — clear chips
        // without deleting the underlying drafts. Kept intact on error.
        composerAtt.clearAttachments();
        await onMetadataUpdated();
      } catch (err) {
        setLocalError(formatApiError(err, "Failed to start workflow chain."));
      } finally {
        setSending(false);
      }
      return;
    }

    const prompt = effectiveDraft.trim();
    const readyAttachments = composerAtt.readyAttachments;
    if (!prompt && readyAttachments.length === 0) return;
    if (targetAgent === "cline" && hasImageAttachment(readyAttachments)) {
      setLocalError(CLINE_IMAGE_UNSUPPORTED_MESSAGE);
      return;
    }
    const scopedSubs = getScopedSubagents(
      extensionsSummary?.subagents ?? [],
      session.workspacePath
    );
    const mentionMatch =
      dismissedSubagentPrompt === draft
        ? null
        : parseLeadingSubagentMention(prompt, scopedSubs);
    const effectivePrompt = mentionMatch ? mentionMatch.body || prompt : prompt;
    const hiddenContext = mentionMatch
      ? buildSubagentHiddenContext(mentionMatch.subagent)
      : undefined;
    const subBinding = mentionMatch
      ? resolveExtensionModelBinding(
          mentionMatch.subagent.modelBinding,
          targetAgent
        )
      : null;
    const submitAgent = subBinding ? subBinding.agentType : targetAgent;
    const submitModel = isModelLocked
      ? undefined
      : subBinding?.model || selectedModel || undefined;
    setSending(true);
    setLocalError(null);
    onClearSessionError();
    try {
      await sendSessionPrompt(session.id, {
        prompt: effectivePrompt,
        agentType: submitAgent,
        model: submitModel,
        attachments: readyAttachments.length > 0 ? readyAttachments : undefined,
        hiddenContext,
      });
      setDraft("");
      setSkillModelHint(null);
      setDismissedSubagentPrompt(null);
      setReplySuggestions(null);
      // Attachments are now bound server-side — clear chips without deleting drafts.
      composerAtt.clearAttachments();
    } catch (err) {
      setLocalError(formatApiError(err, "Failed to send prompt."));
    } finally {
      setSending(false);
    }
  };

  const handlePauseActiveWorkflow = async () => {
    if (!activeWorkflow || workflowActionBusy) return;
    setWorkflowActionBusy(true);
    setLocalError(null);
    try {
      await pauseWorkflowRun(activeWorkflow.id);
      await onMetadataUpdated();
    } catch (err) {
      setLocalError(formatApiError(err, "Failed to pause workflow."));
    } finally {
      setWorkflowActionBusy(false);
    }
  };

  const handleResumeActiveWorkflow = async () => {
    if (!activeWorkflow || workflowActionBusy) return;
    setWorkflowActionBusy(true);
    setLocalError(null);
    try {
      await resumeWorkflowRun(activeWorkflow.id, {
        action: "retry",
        retrySessionMode: "reuse",
      });
      await onMetadataUpdated();
    } catch (err) {
      setLocalError(formatApiError(err, "Failed to resume workflow."));
    } finally {
      setWorkflowActionBusy(false);
    }
  };

  const handleStop = async () => {
    if (stopping) return;
    setStopping(true);
    setLocalError(null);
    try {
      await stopSession(session.id);
      await onMetadataUpdated();
    } catch (err) {
      setLocalError(err instanceof Error ? err.message : "Failed to stop session.");
    } finally {
      setStopping(false);
    }
  };

  const handleQuickStopSubagent = async (subagentId: string) => {
    if (stoppingSubagentIds[subagentId]) return;
    setStoppingSubagentIds((prev) => ({ ...prev, [subagentId]: true }));
    setLocalError(null);
    setSubagentWarning(null);
    try {
      const res = await stopSubagent(session.id, subagentId);
      if (res.warning && res.warning.trim().length > 0) {
        setSubagentWarning(res.warning.trim());
      }
      await onMetadataUpdated();
    } catch (err) {
      setLocalError(
        formatApiError(err, "Failed to stop subagent.")
      );
    } finally {
      setStoppingSubagentIds((prev) => {
        const next = { ...prev };
        delete next[subagentId];
        return next;
      });
    }
  };

  const handleDecidePermission = async (
    permId: string,
    allow: boolean,
    opts?: { reason?: string; answers?: AskQuestionAnswer[] }
  ) => {
    const targetPerm = pendingPermissions.find((p) => p.id === permId);
    setDecidingPermIds((prev) => ({ ...prev, [permId]: true }));
    setLocalError(null);
    try {
      await decidePermission(permId, allow, opts);
      if (targetPerm?.parentSessionId?.trim()) {
        void onMetadataUpdated();
      }
    } catch (err) {
      setLocalError(
        err instanceof Error ? err.message : "Failed to send permission decision."
      );
    } finally {
      setDecidingPermIds((prev) => {
        const next = { ...prev };
        delete next[permId];
        return next;
      });
    }
  };

  handleSendRef.current = handleSend;
  handleDecidePermRef.current = handleDecidePermission;

  const dispatchVoiceTranscriptForSession = useCallback(
    (transcript: string) => {
      const activePerms = pendingPermissionsRef.current;
      dispatchVoiceTranscript({
        transcript,
        voiceSettings: voice.voiceSettings,
        inlinePermissions: activePerms,
        questionDrafts: questionDraftsRef.current,
        isSubagentView: false,
        runtime: voice,
        decidePermission: (permId, allow) => {
          void handleDecidePermRef.current(permId, allow);
        },
        toggleQuestionOption: (permId, opt) => {
          const perm = pendingPermissionsRef.current.find((p) => p.id === permId);
          if (!perm) return;
          const qs = extractQuestionsFromPermission(perm);
          if (qs.length === 0) return;
          setQuestionDrafts((prev) => {
            const cur = prev[permId] ?? { stepIndex: 0, answers: {} };
            const stepIdx = Math.min(Math.max(0, cur.stepIndex ?? 0), qs.length - 1);
            const curStep = cur.answers[stepIdx] ?? { selectedOptions: [], customText: "" };
            const isMulti = qs[stepIdx].isMultiSelect;
            const prevSel = curStep.selectedOptions ?? [];
            const nextSel = isMulti
              ? prevSel.includes(opt)
                ? prevSel.filter((x) => x !== opt)
                : [...prevSel, opt]
              : prevSel.includes(opt)
                ? []
                : [opt];
            const nextDraft: QuestionWizardDraft = {
              ...cur,
              answers: { ...cur.answers, [stepIdx]: { ...curStep, selectedOptions: nextSel } },
            };
            questionDraftsRef.current = { ...questionDraftsRef.current, [permId]: nextDraft };
            return { ...prev, [permId]: nextDraft };
          });
        },
        setQuestionCustomText: (permId, text) => {
          const perm = pendingPermissionsRef.current.find((p) => p.id === permId);
          if (!perm) return;
          const qs = extractQuestionsFromPermission(perm);
          if (qs.length === 0) return;
          setQuestionDrafts((prev) => {
            const cur = prev[permId] ?? { stepIndex: 0, answers: {} };
            const stepIdx = Math.min(Math.max(0, cur.stepIndex ?? 0), qs.length - 1);
            const curStep = cur.answers[stepIdx] ?? { selectedOptions: [], customText: "" };
            const nextDraft: QuestionWizardDraft = {
              ...cur,
              answers: { ...cur.answers, [stepIdx]: { ...curStep, customText: text } },
            };
            questionDraftsRef.current = { ...questionDraftsRef.current, [permId]: nextDraft };
            return { ...prev, [permId]: nextDraft };
          });
        },
        stepQuestion: (permId, delta) => {
          const perm = pendingPermissionsRef.current.find((p) => p.id === permId);
          if (!perm) return;
          const qs = extractQuestionsFromPermission(perm);
          if (qs.length === 0) return;
          setQuestionDrafts((prev) => {
            const cur = prev[permId] ?? { stepIndex: 0, answers: {} };
            const nextStep = Math.min(
              Math.max(0, (cur.stepIndex ?? 0) + delta),
              qs.length - 1
            );
            if (nextStep !== (cur.stepIndex ?? 0)) {
              voice.speakPermissionStep(perm, nextStep, session.projectName, true);
            }
            const nextDraft: QuestionWizardDraft = { ...cur, stepIndex: nextStep };
            questionDraftsRef.current = { ...questionDraftsRef.current, [permId]: nextDraft };
            return { ...prev, [permId]: nextDraft };
          });
        },
        submitQuestionAnswers: (permId) => {
          const perm = pendingPermissionsRef.current.find((p) => p.id === permId);
          if (!perm) return;
          const qs = extractQuestionsFromPermission(perm);
          if (qs.length === 0) return;
          const curDraft = questionDraftsRef.current[permId];
          const answers = buildQuestionAnswers(qs, curDraft);
          const reason = formatAnswerSummary(answers);
          void handleDecidePermRef.current(permId, true, {
            reason: reason.trim().length > 0 ? reason : undefined,
            answers,
          });
        },
        onDictatePrompt: (text, autoSend) => {
          const next = appendTranscriptToPrompt(draftRef.current, text);
          setDraft(next);
          draftRef.current = next;
          if (autoSend && next.trim()) {
            void handleSendRef.current(next);
          }
        },
      });
    },
    [session.projectName, voice]
  );

  useEffect(() => {
    const unregisterMsgs = voice.registerActiveMessagesProvider(() => messagesRef.current);
    const unregisterAuto = voice.registerAutoListenHandler(dispatchVoiceTranscriptForSession);
    return () => {
      unregisterMsgs();
      unregisterAuto();
    };
  }, [dispatchVoiceTranscriptForSession, voice]);

  const directSession = Boolean(autoApprove.sessions[session.id]);
  const projectKey = session.projectName.trim().toLowerCase();
  const inheritedSource: AutoApproveScope | null = directSession
    ? "session"
    : projectKey && autoApprove.projects[projectKey]
      ? "project"
      : autoApprove.global
        ? "global"
        : null;

  const autoApproveLabel = togglingAutoApprove
    ? "Updating..."
    : directSession
      ? "Auto-approve: On"
      : inheritedSource === "project"
        ? "Auto-approve · Project"
        : inheritedSource === "global"
          ? "Auto-approve · Global"
          : "Auto-approve: Off";

  const handleToggleSessionAutoApprove = async () => {
    if (togglingAutoApprove) return;
    setTogglingAutoApprove(true);
    setLocalError(null);
    try {
      const res = await setAutoApprove("session", !directSession, session.id);
      onAutoApproveUpdated(res.autoApprove);
    } catch (err) {
      setLocalError(
        err instanceof Error ? err.message : "Failed to update Auto-approve."
      );
    } finally {
      setTogglingAutoApprove(false);
    }
  };

  useEffect(() => {
    skillsReqSeqRef.current += 1;
    skillsLoadedWsRef.current = null;
    setSkills([]);
    setSkillsError(null);
    setLoadingSkills(false);
    setSlashQuery(null);
  }, [session.workspacePath]);

  const openSkillPicker = async () => {
    const reqSeq = ++skillsReqSeqRef.current;
    setSkillSheetOpen(true);
    setSkillSearch("");
    setSkills([]);
    setLoadingSkills(true);
    setSkillsError(null);
    try {
      const res = await getSkills(session.workspacePath);
      if (skillsReqSeqRef.current !== reqSeq) return;
      setSkills(res.skills);
    } catch (err) {
      if (skillsReqSeqRef.current !== reqSeq) return;
      setSkillsError(
        err instanceof Error ? err.message : "Failed to load skills."
      );
    } finally {
      if (skillsReqSeqRef.current === reqSeq) {
        setLoadingSkills(false);
      }
    }
  };

  const insertSkill = (skill: SkillInfo) => {
    const token = `/${skill.name} `;
    setDraft((prev) => {
      if (!prev.trim()) return token;
      const sep = prev.endsWith(" ") || prev.endsWith("\n") ? "" : " ";
      return `${prev}${sep}${token}`;
    });
    const hint = resolveSkillModelAutoApply({
      skill,
      overlays: extensionsSummary?.skillOverlays,
      currentAgent: targetAgent,
      currentModel: selectedModel,
      existingHint: skillModelHint,
    });
    if (hint) {
      setSelectedAgent(hint.appliedAgent);
      setSelectedModel(hint.appliedModel);
      setSkillModelHint(hint);
    }
    setSkillSheetOpen(false);
    window.setTimeout(() => textareaRef.current?.focus(), 50);
  };

  const activeSubagentMention = useMemo(() => {
    if (dismissedSubagentPrompt === draft) return null;
    const scoped = getScopedSubagents(
      extensionsSummary?.subagents ?? [],
      session.workspacePath
    );
    return parseLeadingSubagentMention(draft, scoped);
  }, [dismissedSubagentPrompt, draft, extensionsSummary, session.workspacePath]);

  const filteredSkills = useMemo(() => {
    const q = skillSearch.trim().toLowerCase();
    if (!q) return skills;
    return skills.filter(
      (s) =>
        s.name.toLowerCase().includes(q) ||
        s.description.toLowerCase().includes(q)
    );
  }, [skills, skillSearch]);

  const agentModels = useMemo(
    () => modelsForAgent(modelsCatalog, targetAgent, availableModels),
    [modelsCatalog, targetAgent, availableModels]
  );
  const agentDefaultModelId = useMemo(
    () => defaultModelIdForAgent(modelsCatalog, targetAgent, defaultModelId),
    [modelsCatalog, targetAgent, defaultModelId]
  );

  const activeModelLabel = useMemo(() => {
    const effective = resolveSessionModelForTargetAgent(
      modelsCatalog,
      session,
      targetAgent,
      selectedModel,
      defaultModelId
    );
    if (!effective) return "Model: Default";
    const found = agentModels.find((m) => m.id === effective);
    return found ? found.name : effective;
  }, [
    modelsCatalog,
    session,
    targetAgent,
    selectedModel,
    defaultModelId,
    agentModels,
  ]);

  const showStreamingUserPrompt = useMemo(() => {
    if (!streamingTurn || !streamingTurn.userPrompt.trim()) return false;
    const lastMsg = messages[messages.length - 1];
    if (!lastMsg) return true;
    return !(
      lastMsg.role === "user" &&
      lastMsg.content.trim() === streamingTurn.userPrompt.trim()
    );
  }, [streamingTurn, messages]);

  const headerTitle = sessionDisplayTitle(session);

  const disabledHint = useMemo(() => {
    if (!isPromptCapableAgent(session.agentType)) {
      return `${session.agentType} sessions are read-only — prompt sending is currently supported for Antigravity, Cline, Grok Build, Devin, OpenCode, and Codex.`;
    }
    return "This session has no workspace path to send prompts to.";
  }, [session.agentType]);

  const headerStatus: Session["status"] =
    pendingPermissions.length > 0
      ? "waiting_permission"
      : isRunning
        ? "running"
        : session.status;

  useEffect(() => {
    if (!composerMenuOpen) return;
    const handleOutside = (e: MouseEvent) => {
      const target = e.target as HTMLElement | null;
      if (target?.closest(".composer-plus-wrap")) return;
      setComposerMenuOpen(false);
    };
    const handleKey = (e: globalThis.KeyboardEvent) => {
      if (e.key === "Escape") setComposerMenuOpen(false);
    };
    document.addEventListener("mousedown", handleOutside);
    document.addEventListener("keydown", handleKey);
    return () => {
      document.removeEventListener("mousedown", handleOutside);
      document.removeEventListener("keydown", handleKey);
    };
  }, [composerMenuOpen]);

  return (
    <>
      <header className="detail-header detail-header--compact">
        <div className="detail-header-top">
          <button
            type="button"
            className="home-topbar-icon-btn"
            aria-label="Back to list"
            onClick={onBack}
          >
            <ArrowLeftIcon size={18} />
          </button>

          <button
            type="button"
            className="detail-title-group detail-title-btn"
            onClick={() => openActionsSheet("overview")}
            title="Tap to view session info & actions"
          >
            <span className="detail-title">{headerTitle}</span>
            <span className="detail-subtitle">
              {session.projectName && <span>{session.projectName}</span>}
              <StatusSpinner
                status={headerStatus}
                waitingSubagents={Boolean(session.waitingSubagents)}
                size="sm"
              />
            </span>
          </button>

          {contextUsage && (
            <span
              className={`context-usage-pill ${
                contextUsage.source === "exact"
                  ? "context-usage-pill--exact"
                  : ""
              }`}
              title={formatContextUsageBreakdown(contextUsage)}
            >
              {formatContextUsageBadge(contextUsage)}
            </span>
          )}

          <button
            type="button"
            className="home-topbar-icon-btn"
            aria-label="Session actions"
            title="Session actions"
            onClick={() => openActionsSheet("overview")}
          >
            <MoreHorizontalIcon size={18} />
          </button>
        </div>

        <div className="detail-header-tabs-row">
          <div className="segmented detail-tabs-compact" role="tablist" aria-label="Session view mode">
            <button
              type="button"
              className={`segmented-btn ${
                tab === "chat" ? "segmented-btn--active" : ""
              }`}
              onClick={() => setTab("chat")}
            >
              Chat
            </button>
            <button
              type="button"
              className={`segmented-btn ${
                tab === "diff" ? "segmented-btn--active" : ""
              }`}
              onClick={() => setTab("diff")}
            >
              Diff
            </button>
            <button
              type="button"
              className={`segmented-btn ${
                tab === "files" ? "segmented-btn--active" : ""
              }`}
              onClick={() => {
                if (tab === "files") {
                  setTab("chat");
                } else {
                  setFileOpenTarget((prev) => ({ ...prev, seq: prev.seq + 1 }));
                  setTab("files");
                }
              }}
            >
              Files
              {filesBadge.fileCount > 0 ? ` (${filesBadge.fileCount})` : ""}
              {filesBadge.hasDirtyOrComments ? " •" : ""}
            </button>
          </div>

          <div className="detail-quick-toggles">
            <button
              type="button"
              className={`detail-quick-auto ${
                directSession
                  ? "is-direct"
                  : inheritedSource
                    ? "is-inherited"
                    : ""
              }`}
              aria-pressed={directSession}
              disabled={togglingAutoApprove}
              title={
                !directSession && inheritedSource
                  ? `${autoApproveLabel} (inherited — tap to override)`
                  : autoApproveLabel
              }
              onClick={() => void handleToggleSessionAutoApprove()}
            >
              <span className="auto-approve-dot" aria-hidden="true" />
              <span>Auto</span>
            </button>

            <button
              type="button"
              className={`detail-quick-icon-btn${
                voice.voiceSettings.enabled ? " is-active" : ""
              }`}
              aria-pressed={voice.voiceSettings.enabled}
              aria-label={voice.voiceSettings.enabled ? "Disable Voice" : "Enable Voice"}
              title={voice.voiceSettings.enabled ? "Voice: On" : "Voice: Off"}
              onClick={() => {
                const next = !voice.voiceSettings.enabled;
                if (next) voice.unlockAudio();
                voice.updateVoiceSettings({ enabled: next });
              }}
            >
              {voice.voiceSettings.enabled ? (
                <VolumeIcon size={15} />
              ) : (
                <VolumeOffIcon size={15} />
              )}
            </button>

            {voice.voiceSettings.enabled && (
              <button
                type="button"
                className="detail-quick-icon-btn"
                aria-label="Voice settings"
                title="Voice settings"
                onClick={() => voice.setVoiceSettingsModalOpen(true)}
              >
                <SettingsIcon size={14} />
              </button>
            )}

            {editors?.localSupported &&
              editors.editors.length > 0 &&
              session.workspacePath.trim().length > 0 && (
                <div className="detail-editor-actions">
                  <button
                    type="button"
                    className="btn btn--sm"
                    onClick={() => {
                      void openInEditor({
                        targetType: "project",
                        sessionId: session.id,
                      }).catch((err) =>
                        setLocalError(
                          formatApiError(err, "Failed to open project in editor.")
                        )
                      );
                    }}
                  >
                    Editor
                  </button>
                  <button
                    type="button"
                    className="btn btn--sm"
                    onClick={() => {
                      void openProjectFolder({ sessionId: session.id }).catch(
                        (err) =>
                          setLocalError(
                            formatApiError(err, "Failed to open project folder.")
                          )
                      );
                    }}
                  >
                    Finder
                  </button>
                </div>
              )}
          </div>
        </div>
      </header>

      {(localError || sessionError) && (
        <div className="banner banner--error">
          <span>{localError ?? sessionError}</span>
          <button
            type="button"
            className="banner-dismiss"
            aria-label="Dismiss error"
            onClick={() => {
              setLocalError(null);
              onClearSessionError();
            }}
          >
            ×
          </button>
        </div>
      )}

      {subagentWarning && (
        <div className="banner banner--warn" role="status">
          <span>⚠ {subagentWarning}</span>
          <button
            type="button"
            className="banner-dismiss"
            aria-label="Dismiss warning"
            onClick={() => setSubagentWarning(null)}
          >
            ×
          </button>
        </div>
      )}

      <div className={`session-split-body${tab !== "chat" ? " has-right-split" : ""}`}>
        <div className={`session-chat-pane${tab !== "chat" ? " is-hidden-narrow" : ""}`}>
          {activeWorkflow && (
            <div
              className={`chat-workflow-bar chat-workflow-bar--${activeWorkflow.status}`}
              role="region"
              aria-label="Attached workflow"
            >
              <div className="chat-workflow-bar-info">
                <span className={`wf-pill wf-pill--${activeWorkflow.status}`}>
                  {workflowRunStatusLabel(activeWorkflow.status)}
                </span>
                <span className="chat-workflow-bar-title">
                  {activeWorkflow.name || activeWorkflow.id} ·{" "}
                  {workflowRunProgressLabel(activeWorkflow)}
                </span>
              </div>

              <div className="chat-workflow-bar-actions">
                {workflowStepSessionId && (
                  <button
                    type="button"
                    className="btn btn--subagent btn--sm"
                    onClick={() => onSelectSession(workflowStepSessionId)}
                  >
                    Open step session →
                  </button>
                )}
                {activeWorkflow.status === "running" && (
                  <button
                    type="button"
                    className="btn btn--sm wf-btn-warn"
                    disabled={workflowActionBusy}
                    onClick={() => void handlePauseActiveWorkflow()}
                  >
                    {workflowActionBusy ? "..." : "Pause"}
                  </button>
                )}
                {(activeWorkflow.status === "paused" ||
                  activeWorkflow.status === "failed") && (
                  <button
                    type="button"
                    className="btn btn--primary btn--sm"
                    disabled={workflowActionBusy}
                    onClick={() => void handleResumeActiveWorkflow()}
                  >
                    {workflowActionBusy ? "..." : "Resume"}
                  </button>
                )}
                <button
                  type="button"
                  className="btn btn--sm"
                  onClick={() => onOpenWorkflowRun(activeWorkflow.id)}
                >
                  Open Workflow
                </button>
              </div>
            </div>
          )}

          {session.branchOrigin && messages.length === 0 && (
            <div
              className="branch-origin-banner"
              role="region"
              aria-label="Branch source"
            >
              <div className="branch-origin-text">
                <span className="branch-badge">⑂ Branch</span>
                <span className="branch-origin-desc">
                  {formatBranchOriginBanner(session.branchOrigin)}
                </span>
              </div>
              {branchSourceSession && (
                <button
                  type="button"
                  className="branch-origin-btn"
                  onClick={() => onSelectSession(branchSourceSession.id)}
                >
                  Open source →
                </button>
              )}
            </div>
          )}

          <div className="chat-scroll-wrap">
          <div className="chat-scroll" ref={chatScrollRef}>
            {hasMore && nextBeforeStep !== null && (
              <div className="load-more-wrap" ref={loadOlderSentinelRef}>
                {loadingOlder ? (
                  <div className="load-more-indicator" role="status" aria-live="polite">
                    <span className="status-spinner status-spinner-run status-spinner--sm" />
                    <span>Loading older messages…</span>
                  </div>
                ) : (
                  <button
                    type="button"
                    className="btn btn--sm load-more-btn"
                    onClick={() => void handleLoadOlder()}
                  >
                    Load older messages
                  </button>
                )}
              </div>
            )}

            {loadingMessages && messages.length === 0 && !streamingTurn ? (
              <div className="empty-state">
                <p className="empty-state-title">Loading conversation...</p>
              </div>
            ) : messages.length === 0 &&
              !streamingTurn &&
              (session.subagents?.length ?? 0) === 0 ? (
              <div className="empty-state">
                <p className="empty-state-title">No messages yet</p>
                <p className="empty-state-desc">
                  Send a prompt below to start chatting with the agent.
                </p>
              </div>
            ) : (
              buildChatStreamItems(messages, {
                hasBranchOrigin: Boolean(session.branchOrigin),
                hasMoreMessages: hasMore,
                subagents: session.subagents,
              }).map((streamItem) => {
                if (streamItem.type === "branch_divider") {
                  return (
                    <BranchDivider
                      key={streamItem.key}
                      sourceTitle={session.branchOrigin?.sourceSessionTitle}
                      onOpenSource={
                        branchSourceSession
                          ? () => onSelectSession(branchSourceSession.id)
                          : undefined
                      }
                    />
                  );
                }
                if (streamItem.type === "tool_group") {
                  const mdToolFiles = extractMarkdownToolFiles(streamItem.steps);
                  return (
                    <div key={streamItem.key} className="tool-group-with-chips">
                      <ToolGroup steps={streamItem.steps} />
                      {mdToolFiles.length > 0 && (
                        <MarkdownFileChips
                          files={mdToolFiles}
                          onOpenFile={(p) => openFileInSplit(p)}
                        />
                      )}
                    </div>
                  );
                }
                if (streamItem.type === "subagent_group") {
                  return (
                    <InlineSubagentGroup
                      key={streamItem.key}
                      parentSessionId={session.id}
                      items={streamItem.items}
                      stoppingIds={stoppingSubagentIds}
                      onOpenSubagent={onOpenSubagent}
                      onStopSubagent={(subId) => void handleQuickStopSubagent(subId)}
                    />
                  );
                }
                if (streamItem.type === "subagents_fallback") {
                  return (
                    <SubagentsCard
                      key={streamItem.key}
                      session={session}
                      subagents={streamItem.subagents}
                      stoppingIds={stoppingSubagentIds}
                      idleExpanded={idleSubagentsExpanded}
                      finishedExpanded={finishedSubagentsExpanded}
                      onToggleIdleExpanded={() =>
                        setIdleSubagentsExpanded((v) => !v)
                      }
                      onToggleFinishedExpanded={() =>
                        setFinishedSubagentsExpanded((v) => !v)
                      }
                      onOpenSubagent={onOpenSubagent}
                      onStopSubagent={(subId) => void handleQuickStopSubagent(subId)}
                    />
                  );
                }
                const msg = streamItem.message;
                const isUser = msg.role === "user";
                const prettyToolArgs = formatJsonPretty(msg.toolArgs);
                const showToolBlock =
                  !isUser &&
                  msg.toolName.trim().length > 0 &&
                  !shouldHideRedundantSubagentToolBlock(msg);
                const messageQuestions = !isUser
                  ? extractQuestionsFromMessage(msg)
                  : null;
                const showMessageContent = shouldRenderMessageContent(
                  msg,
                  isUser,
                  showToolBlock
                );
                const resolvedMsgAgent = !isUser
                  ? msg.agentType || session.agentType
                  : undefined;
                const resolvedModelShort = resolvedMsgAgent
                  ? formatModelShortLabel(
                      msg.model,
                      modelsForAgent(modelsCatalog, resolvedMsgAgent, availableModels)
                    )
                  : formatModelShortLabel(msg.model, availableModels);
                const key = streamItem.key;

                return (
                  <div
                    key={key}
                    className={`msg-row ${
                      isUser ? "msg-row--user" : "msg-row--assistant"
                    }`}
                  >
                    <div
                      className={`msg-bubble ${
                        isUser ? "msg-bubble--user" : "msg-bubble--assistant"
                      }`}
                    >
                      {!isUser && resolvedMsgAgent && (
                        <div className="msg-assistant-header">
                          <span className="msg-assistant-dot" aria-hidden="true" />
                          <CodingAgentIcon agentType={resolvedMsgAgent} size={13} />
                          <span className="msg-model-label">
                            {resolvedModelShort || agentDisplayName(resolvedMsgAgent)}
                          </span>
                        </div>
                      )}

                      {!isUser && msg.thinking.trim().length > 0 && (
                        <CollapsibleBlock
                          label="💭 Thinking"
                          content={msg.thinking}
                        />
                      )}

                      {showToolBlock && (
                        <CollapsibleBlock
                          label={`🛠 Tool: ${msg.toolName}`}
                          content={
                            prettyToolArgs ||
                            msg.toolArgs ||
                            msg.content.trim() ||
                            "(no arguments)"
                          }
                        />
                      )}

                      {messageQuestions && messageQuestions.length > 0 ? (
                        <MessageQuestionsList questions={messageQuestions} />
                      ) : (
                        showMessageContent &&
                        (isUser ? (
                          <MarkdownContent
                            content={msg.content}
                            preserveLineBreaks
                            highlightSkills
                            highlightAgentMentions
                            onOpenFileLink={openFileInSplit}
                          />
                        ) : (
                          <MarkdownContent
                            content={msg.content}
                            onOpenFileLink={openFileInSplit}
                          />
                        ))
                      )}

                      <MessageAttachments
                        attachments={msg.attachments}
                        sessionId={session.id}
                        workspacePath={session.workspacePath}
                        onPreview={openPreviewForAttachment}
                        onOpenFile={(p) => openFileInSplit(p)}
                      />
                    </div>

                    <div className="msg-meta">
                      {msg.isBranchContext && (
                        <span className="branch-context-badge">Parent branch</span>
                      )}
                      {msg.agentType &&
                        (session.isMultiAgent ||
                          msg.agentType !== session.agentType) && (
                          <span className="msg-agent-badge">
                            <CodingAgentIcon agentType={msg.agentType} size={12} />
                            <span>{agentDisplayName(msg.agentType)}</span>
                          </span>
                        )}
                      {!isUser && resolvedModelShort && <span>{resolvedModelShort}</span>}
                      {msg.createdAt > 0 && <span>{formatTime(msg.createdAt)}</span>}
                      {canBranchFromSession && (
                        <button
                          type="button"
                          className="msg-branch-btn"
                          onClick={() => openBranchSheet(msg)}
                          aria-label={`Branch from step ${msg.stepIndex}`}
                        >
                          <span className="msg-branch-pill">⑂ Branch</span>
                        </button>
                      )}
                      {!isUser &&
                        voice.voiceSettings.enabled &&
                        voice.capabilities.ttsSupported &&
                        sanitizeForSpeech(msg.content, { lang: voice.voiceSettings.lang }).length >
                          0 && (
                          <button
                            type="button"
                            className={`voice-msg-speak-btn ${
                              voice.speaking && voice.speakingMessageId === key ? "is-speaking" : ""
                            }`}
                            aria-label={
                              voice.speaking && voice.speakingMessageId === key
                                ? "Stop reading message"
                                : "Read message"
                            }
                            onClick={() => {
                              if (voice.speaking && voice.speakingMessageId === key) {
                                voice.stopSpeaking();
                              } else {
                                voice.speakMessage({ id: key, content: msg.content });
                              }
                            }}
                          >
                            {voice.speaking && voice.speakingMessageId === key ? "⏹ Stop" : "🔊 Read"}
                          </button>
                        )}
                    </div>
                  </div>
                );
              })
            )}

            {streamingTurn && (
              <>
                {showStreamingUserPrompt && (
                  <div className="msg-row msg-row--user">
                    <div className="msg-bubble msg-bubble--user">
                      <MarkdownContent
                        content={streamingTurn.userPrompt}
                        preserveLineBreaks
                        highlightSkills
                        highlightAgentMentions
                        onOpenFileLink={openFileInSplit}
                      />
                      <MessageAttachments
                        attachments={streamingTurn.attachments ?? []}
                        sessionId={session.id}
                        workspacePath={session.workspacePath}
                        onPreview={openPreviewForAttachment}
                        onOpenFile={(p) => openFileInSplit(p)}
                      />
                    </div>
                  </div>
                )}

                <StreamingTurnView
                  turn={streamingTurn}
                  agentType={session.agentType}
                  modelLabel={formatModelShortLabel(
                    session.model,
                    modelsForAgent(modelsCatalog, session.agentType, availableModels)
                  )}
                  onOpenFileLink={openFileInSplit}
                />
              </>
            )}

            {pendingPermissions.map((perm) => {
              const questions = extractQuestionsFromPermission(perm);
              const busy = Boolean(decidingPermIds[perm.id]);
              if (questions.length > 0) {
                return (
                  <QuestionWizardCard
                    key={perm.id}
                    perm={perm}
                    questions={questions}
                    draft={questionDrafts[perm.id]}
                    busy={busy}
                    onDraftChange={(updater) => {
                      setQuestionDrafts((prev) => {
                        const current = prev[perm.id] ?? {
                          stepIndex: 0,
                          answers: {},
                        };
                        const updated = updater(current);
                        if (updated.stepIndex !== current.stepIndex) {
                          voice.speakPermissionStep(
                            perm,
                            updated.stepIndex,
                            session.projectName,
                            true
                          );
                        }
                        return {
                          ...prev,
                          [perm.id]: updated,
                        };
                      });
                    }}
                    onSubmit={(permId, answers, reason) =>
                      void handleDecidePermission(permId, true, {
                        reason: reason.trim().length > 0 ? reason : undefined,
                        answers,
                      })
                    }
                    onSkip={(permId) =>
                      void handleDecidePermission(permId, false)
                    }
                    onOpenSubagent={onOpenSubagent}
                  />
                );
              }
              return (
                <PermissionCard
                  key={perm.id}
                  perm={perm}
                  busy={busy}
                  onDecide={(permId, allow) =>
                    void handleDecidePermission(permId, allow)
                  }
                  onOpenSubagent={onOpenSubagent}
                />
              );
            })}

            {activeWorkflow &&
              activeWorkflow.status === "waiting_checkpoint" && (
                <WorkflowCheckpointCard
                  run={activeWorkflow}
                  compact
                  onOpenSession={
                    workflowStepSessionId
                      ? (sid) => onSelectSession(sid)
                      : undefined
                  }
                  onAfterDecision={onMetadataUpdated}
                />
              )}

            <div ref={chatEndRef} />
          </div>
          <ScrollToBottomButton
            targetRef={chatScrollRef}
            watchKey={`${session.id}:${messages.length}:${streamingWatchKey}`}
          />
          </div>

          <VoiceStatusStrip embedded />
          {(() => {
            const lastMsg = messages[messages.length - 1];
            const suggestionMessageKey = replySuggestionMessageKey(
              session.id,
              lastMsg
            );
            const showReplySuggestions = shouldShowReplySuggestions({
              canSendPrompt,
              sessionStatus: isRunning ? "running" : session.status,
              waitingSubagents: session.waitingSubagents,
              pendingPermissionCount: pendingPermissions.length,
              workflowLocked,
              hasWaitingWorkflowCheckpoint:
                activeWorkflow?.status === "waiting_checkpoint",
              sending,
              draft,
              hasAttachedWorkflow: Boolean(attachDraft),
              readyAttachmentCount: composerAttItems.length,
              voiceListening: voice.listening,
              pickerOpen: skillSheetOpen || composerMention.isOpen,
              messageKey: suggestionMessageKey,
              dismissedMessageKey: dismissedSuggestionKeys[session.id] ?? "",
              result: replySuggestions,
            });
            return showReplySuggestions && replySuggestions ? (
              <ReplySuggestionBar
                suggestions={replySuggestions.suggestions}
                disabled={sending}
                onSelect={(suggestion) => void handleSend(suggestion.text)}
                onDismiss={() =>
                  setDismissedSuggestionKeys((prev) => ({
                    ...prev,
                    [session.id]: suggestionMessageKey,
                  }))
                }
              />
            ) : null;
          })()}
          <div
            className="composer"
            onDragOver={handleComposerDragOver}
            onDrop={handleComposerDrop}
          >
            {!canSendPrompt ? (
              <div className="composer-hint">{disabledHint}</div>
            ) : workflowLocked && activeWorkflow ? (
              <div className="composer-workflow-lock" role="status">
                <div className="composer-workflow-lock-text">
                  A workflow is running a step on this session — pause it to send
                  a manual message.
                </div>
                <div className="composer-workflow-lock-actions">
                  <button
                    type="button"
                    className="btn btn--sm wf-btn-warn"
                    disabled={workflowActionBusy}
                    onClick={() => void handlePauseActiveWorkflow()}
                  >
                    {workflowActionBusy ? "..." : "⏸ Pause Workflow"}
                  </button>
                  <button
                    type="button"
                    className="btn btn--sm"
                    onClick={() => onOpenWorkflowRun(activeWorkflow.id)}
                  >
                    Open Workflow
                  </button>
                </div>
              </div>
            ) : (
              <>
                <input
                  ref={composerFileInputRef}
                  type="file"
                  accept={fileAcceptForAgent(targetAgent)}
                  multiple
                  hidden
                  onChange={(e) => {
                    const files = e.target.files;
                    e.target.value = "";
                    void handleComposerFilesPicked(files);
                  }}
                />

                <WorkflowAttachBar
                  draft={attachDraft}
                  templates={workflowTemplates}
                  sessions={sessions}
                  runs={workflowRuns}
                  currentSession={session}
                  sessionStatus={session.status}
                  onQuickQueueNow={(nextDraft) =>
                    void handleSend("", nextDraft)
                  }
                  quickQueueDisabled={
                    sending ||
                    workflowLocked ||
                    !canSendPrompt ||
                    hasActiveWorkflow
                  }
                  forceOpenEditorSeq={attachEditorSeq}
                  streamingTurns={streamingTurns}
                  disabled={
                    sending ||
                    workflowLocked ||
                    !canSendPrompt ||
                    hasActiveWorkflow
                  }
                  onChange={handleAttachDraftChange}
                  prompt={draft}
                  composerAttachmentCount={composerAtt.readyAttachments.length}
                  availableModels={availableModels}
                  defaultModelId={defaultModelId}
                  projects={projects}
                  onTemplateSaved={async () => {
                    await onMetadataUpdated();
                  }}
                  menuOpen={attachMenuOpen}
                  onMenuOpenChange={setAttachMenuOpen}
                />

                <AttachmentStrip
                  items={composerAttItems}
                  sessionId={session.id}
                  workspacePath={session.workspacePath}
                  disabled={sending}
                  onRemove={composerAtt.removeAttachment}
                  onRetry={(clientId) => void composerAtt.retryAttachment(clientId)}
                  onPreviewImage={openPreviewForAttachment}
                />

                {slashQuery !== null && (
                  <SlashSkillPicker
                    skills={inlineFilteredSkills}
                    loading={loadingSkills}
                    error={skillsError}
                    selectedIndex={inlineSkillIndex}
                    query={slashQuery.query}
                    onSelect={applyInlineSkill}
                  />
                )}

                {composerMention.isOpen && slashQuery === null && (
                  <FileMentionPicker
                    files={composerMention.files}
                    subagents={composerSubagentMatches}
                    loading={composerMention.loading}
                    error={composerMention.error}
                    truncated={composerMention.truncated}
                    selectedIndex={atSelectedIndex}
                    query={composerMention.query?.query}
                    onSelectSubagent={applyInlineSubagent}
                    onSelect={(file) => {
                      const q = composerMention.query;
                      if (!q) return;
                      const selection = applyFileMentionSelection(draft, q, file.relPath);
                      composerMention.dismiss();
                      composerAtt.addWorkspaceFile(file);
                      setDraft(selection.text);
                      window.requestAnimationFrame(() => {
                        const el = textareaRef.current;
                        if (el) {
                          el.focus();
                          el.setSelectionRange(selection.cursor, selection.cursor);
                        }
                      });
                    }}
                  />
                )}

                {skillModelHint && (
                  <div className="ext-composer-pill">
                    <span>
                      Model from <code>/{skillModelHint.skillName}</code>:{" "}
                      <strong>
                        {extensionAgentLabel(skillModelHint.appliedAgent)}
                        {skillModelHint.appliedModel
                          ? ` (${skillModelHint.appliedModel})`
                          : ""}
                      </strong>
                    </span>
                    <button
                      type="button"
                      className="ext-chip-action"
                      onClick={() => {
                        setSelectedAgent(skillModelHint.prevAgent);
                        setSelectedModel(skillModelHint.prevModel);
                        setSkillModelHint(null);
                      }}
                    >
                      Undo
                    </button>
                  </div>
                )}

                {activeSubagentMention && (
                  <div className="ext-composer-pill ext-composer-pill--subagent">
                    <span>
                      Route to{" "}
                      <strong>
                        @{activeSubagentMention.subagent.handle}
                      </strong>{" "}
                      · {activeSubagentMention.subagent.name}
                      {activeSubagentMention.subagent.permissionMode ===
                        "read_only" && (
                        <span className="ext-badge ext-badge--ro">Read-only</span>
                      )}
                    </span>
                    <button
                      type="button"
                      className="ext-chip-action"
                      onClick={() => setDismissedSubagentPrompt(draft)}
                    >
                      Send as plain text
                    </button>
                  </div>
                )}

                <div className="composer-card">
                  <textarea
                    ref={textareaRef}
                    rows={1}
                    className="composer-textarea composer-card-textarea"
                    placeholder="Message the agent..."
                    value={draft}
                    onChange={(e) => {
                      const next = e.target.value;
                      setDraft(next);
                      syncComposerAutocomplete(next, e.target.selectionStart ?? next.length);
                    }}
                    onSelect={syncComposerMention}
                    onKeyUp={syncComposerMention}
                    onClick={syncComposerMention}
                    onKeyDown={handleComposerKeyDown}
                    onPaste={handleComposerPaste}
                    disabled={sending}
                  />

                  <div className="composer-card-footer">
                    <div className="composer-card-tools">
                      <div className="composer-plus-wrap">
                        <button
                          type="button"
                          className={`composer-plus-btn${
                            composerMenuOpen || attachDraft !== null ? " is-active" : ""
                          }`}
                          disabled={sending}
                          aria-label="Add to message"
                          aria-expanded={composerMenuOpen}
                          title="Attach files, insert skill (/), attach workflow"
                          onClick={() => setComposerMenuOpen((prev) => !prev)}
                        >
                          <PlusIcon size={17} />
                        </button>

                        {composerMenuOpen && (
                          <div
                            className="composer-plus-popover"
                            role="menu"
                            aria-label="Attachment actions"
                          >
                            <button
                              type="button"
                              role="menuitem"
                              className="composer-plus-item"
                              disabled={sending}
                              onClick={() => {
                                setComposerMenuOpen(false);
                                composerFileInputRef.current?.click();
                              }}
                            >
                              <PaperclipIcon size={16} />
                              <span className="composer-plus-item-text">
                                <span className="composer-plus-item-title">
                                  {!targetSupportsImages
                                    ? "Attach text file"
                                    : "Attach image / file"}
                                </span>
                                <span className="composer-plus-item-desc">
                                  {!targetSupportsImages
                                    ? "Cline only supports text files"
                                    : "Upload images, source code, or logs"}
                                </span>
                              </span>
                            </button>

                            <button
                              type="button"
                              role="menuitem"
                              className="composer-plus-item"
                              disabled={sending}
                              onClick={() => {
                                setComposerMenuOpen(false);
                                insertComposerAtTrigger();
                              }}
                            >
                              <FileTextIcon size={16} />
                              <span className="composer-plus-item-text">
                                <span className="composer-plus-item-title">
                                  Reference file (@)
                                </span>
                                <span className="composer-plus-item-desc">
                                  Search and attach a workspace file
                                </span>
                              </span>
                            </button>

                            <button
                              type="button"
                              role="menuitem"
                              className="composer-plus-item"
                              onClick={() => {
                                setComposerMenuOpen(false);
                                void openSkillPicker();
                              }}
                            >
                              <CommandIcon size={16} />
                              <span className="composer-plus-item-text">
                                <span className="composer-plus-item-title">
                                  Insert Skill (/)
                                </span>
                                <span className="composer-plus-item-desc">
                                  Quickly invoke a skill or slash command
                                </span>
                              </span>
                            </button>

                            <button
                              type="button"
                              role="menuitem"
                              className="composer-plus-item"
                              disabled={
                                sending ||
                                workflowLocked ||
                                !canSendPrompt ||
                                hasActiveWorkflow ||
                                session.isMultiAgent ||
                                targetAgent !== "antigravity"
                              }
                              onClick={() => {
                                setComposerMenuOpen(false);
                                if (attachDraft !== null) {
                                  setAttachEditorSeq((seq) => seq + 1);
                                } else {
                                  setAttachMenuOpen((prev) => !prev);
                                }
                              }}
                            >
                              <WorkflowIcon size={16} />
                              <span className="composer-plus-item-text">
                                <span className="composer-plus-item-title">
                                  {attachDraft !== null
                                    ? `Edit Workflow chain (${attachDraft.steps.length})`
                                    : "Attach Workflow chain"}
                                </span>
                                <span className="composer-plus-item-desc">
                                  {hasActiveWorkflow
                                    ? "Session already has a running workflow"
                                    : "Chain multiple steps or pick a template"}
                                </span>
                              </span>
                            </button>
                          </div>
                        )}
                      </div>

                      <button
                        type="button"
                        className={`composer-pill composer-pill--compact composer-pill--agent ${
                          isHandoffTarget ? "composer-pill--handoff" : ""
                        }`}
                        title={targetAgentName}
                        onClick={() => setAgentSheetOpen(true)}
                      >
                        <CodingAgentIcon agentType={targetAgent} size={13} />
                        <span className="composer-pill-agent-label">{targetAgentName}</span>
                      </button>

                      {isModelLocked ? (
                        <span
                          className="composer-pill composer-pill--compact composer-pill--model"
                          title={`Current model for ${targetAgentName} session (read-only)`}
                        >
                          <span className="composer-pill-truncate">
                            {targetAgent === session.agentType && session.model.trim()
                              ? session.model.trim()
                              : `${targetAgentName} default`}
                          </span>
                        </span>
                      ) : (
                        <button
                          type="button"
                          className="composer-pill composer-pill--compact composer-pill--model"
                          onClick={() => setModelSheetOpen(true)}
                        >
                          <span className="composer-pill-truncate">
                            {activeModelLabel}
                          </span>
                        </button>
                      )}
                    </div>

                    <div className="composer-card-actions">
                      {voice.voiceSettings.enabled && voice.capabilities.sttSupported && (
                        <button
                          type="button"
                          className={`composer-action-icon-btn voice-mic-btn ${
                            voice.listening ? "is-listening" : ""
                          }`}
                          aria-label={voice.listening ? "Stop listening" : "Dictate prompt"}
                          aria-pressed={voice.listening}
                          disabled={sending}
                          onClick={() => {
                            if (voice.listening) {
                              voice.stopListening();
                            } else {
                              voice.startListening(dispatchVoiceTranscriptForSession);
                            }
                          }}
                        >
                          {voice.listening ? (
                            <StopSquareIcon size={13} />
                          ) : (
                            <MicIcon size={16} />
                          )}
                        </button>
                      )}

                      {isRunning && (
                        <button
                          type="button"
                          className="composer-action-icon-btn composer-stop-btn"
                          disabled={stopping}
                          onClick={() => void handleStop()}
                          aria-label="Stop session"
                          title="Stop session"
                        >
                          <StopSquareIcon size={12} />
                        </button>
                      )}

                      {shouldShowComposerSendButton({
                        isRunning,
                        hasAttachDraft: attachDraft !== null,
                        hasActiveWorkflow,
                        canSendPrompt,
                        workflowLocked,
                      }) && (
                        <button
                          type="button"
                          className="composer-send-btn"
                          disabled={
                            !canSubmitComposer({
                              prompt: draft,
                              attachDraft,
                              sending,
                              attachments: composerAttItems,
                            })
                          }
                          onClick={() => void handleSend()}
                          aria-label="Send prompt"
                          title="Send prompt"
                        >
                          <ArrowUpIcon size={17} />
                        </button>
                      )}
                    </div>
                  </div>
                </div>
              </>
            )}
          </div>
        </div>
        {tab === "diff" && (
          <div className="session-right-split-pane">
            <DiffPanel
              sessionId={session.id}
              refreshSignal={refreshSignal}
              editors={editors}
              onOpenFile={(p) => openFileInSplit(p)}
            />
          </div>
        )}
        {tab === "files" && (
          <div className="session-right-split-pane">
            <MarkdownPanel
              sessionId={session.id}
              initialPath={fileOpenTarget.path}
              initialLine={fileOpenTarget.line}
              initialEndLine={fileOpenTarget.endLine}
              openSeq={fileOpenTarget.seq}
              refreshSignal={refreshSignal}
              editors={editors}
              onSendPrompt={handleSendFilePanelPrompt}
              onClose={() => setTab("chat")}
              onStatusChange={setFilesBadge}
            />
          </div>
        )}
      </div>

      {agentSheetOpen && (
        <div
          className="sheet-backdrop"
          onClick={(e) => {
            if (e.target === e.currentTarget) setAgentSheetOpen(false);
          }}
        >
          <div className="sheet" role="dialog" aria-label="Select Agent">
            <div className="sheet-handle" />
            <div className="sheet-header">
              <h3 className="sheet-title">Select Agent for this turn</h3>
              <button
                type="button"
                className="icon-btn"
                aria-label="Close"
                onClick={() => setAgentSheetOpen(false)}
              >
                ×
              </button>
            </div>
            <div className="sheet-body">
              <div className="option-list">
                {SUPPORTED_AGENT_OPTIONS.map((opt) => {
                  const isSelected = targetAgent === opt.value;
                  const isCurrent = session.agentType === opt.value;
                  return (
                    <button
                      key={opt.value}
                      type="button"
                      className={`option-item ${
                        isSelected ? "option-item--selected" : ""
                      }`}
                      onClick={() => {
                        setSelectedAgent(opt.value);
                        setSelectedModel("");
                        setAgentSheetOpen(false);
                      }}
                    >
                      <div className="option-main">
                        <span className="option-name">{opt.label}</span>
                        <span className="option-desc">
                          {isCurrent
                            ? "Current session agent"
                            : "Automatically hands off delta context on send"}
                        </span>
                      </div>
                      {isSelected && <span className="option-check">✓</span>}
                    </button>
                  );
                })}
              </div>
            </div>
          </div>
        </div>
      )}

      {modelSheetOpen && (
        <div
          className="sheet-backdrop"
          onClick={(e) => {
            if (e.target === e.currentTarget) setModelSheetOpen(false);
          }}
        >
          <div className="sheet" role="dialog" aria-label="Select Model">
            <div className="sheet-handle" />
            <div className="sheet-header">
              <h3 className="sheet-title">Select Model · {targetAgentName}</h3>
              <div style={{ display: "flex", alignItems: "center", gap: "6px" }}>
                {onRefreshModels && (
                  <button
                    type="button"
                    className="chip"
                    disabled={refreshingModels}
                    onClick={() => void onRefreshModels()}
                  >
                    {refreshingModels ? "Loading..." : "Refresh"}
                  </button>
                )}
                <button
                  type="button"
                  className="icon-btn"
                  aria-label="Close"
                  onClick={() => setModelSheetOpen(false)}
                >
                  ×
                </button>
              </div>
            </div>
            <div className="sheet-body">
              <div className="option-list">
                <button
                  type="button"
                  className={`option-item ${
                    selectedModel === "" ? "option-item--selected" : ""
                  }`}
                  onClick={() => {
                    setSelectedModel("");
                    setModelSheetOpen(false);
                  }}
                >
                  <div className="option-main">
                    <span className="option-name">Server default</span>
                    <span className="option-desc">
                      {agentDefaultModelId
                        ? `Current: ${agentDefaultModelId}`
                        : `Configured ${targetAgentName} default`}
                    </span>
                  </div>
                  {selectedModel === "" && <span>✓</span>}
                </button>

                {agentModels.map((model) => (
                  <button
                    key={model.id}
                    type="button"
                    className={`option-item ${
                      selectedModel === model.id ? "option-item--selected" : ""
                    }`}
                    onClick={() => {
                      setSelectedModel(model.id);
                      setModelSheetOpen(false);
                    }}
                  >
                    <div className="option-main">
                      <span className="option-name">{model.name}</span>
                      <span className="option-desc mono">
                        {model.provider ? `${model.provider} · ` : ""}
                        {model.id}
                        {model.isDefault ? " · default" : ""}
                      </span>
                    </div>
                    {selectedModel === model.id && <span>✓</span>}
                  </button>
                ))}

                {agentModels.length === 0 && (
                  <p className="empty-state-desc" style={{ margin: "6px 2px" }}>
                    No models loaded for {targetAgentName}. Click Refresh to fetch from CLI.
                  </p>
                )}
              </div>
            </div>
          </div>
        </div>
      )}

      {skillSheetOpen && (
        <div
          className="sheet-backdrop"
          onClick={(e) => {
            if (e.target === e.currentTarget) setSkillSheetOpen(false);
          }}
        >
          <div className="sheet" role="dialog" aria-label="Insert Skill">
            <div className="sheet-handle" />
            <div className="sheet-header">
              <h3 className="sheet-title">Insert Skill (/)</h3>
              <button
                type="button"
                className="icon-btn"
                aria-label="Close"
                onClick={() => setSkillSheetOpen(false)}
              >
                ×
              </button>
            </div>
            <div className="sheet-body">
              <input
                type="search"
                className="text-input"
                placeholder="Search skills..."
                value={skillSearch}
                onChange={(e) => setSkillSearch(e.target.value)}
              />

              {loadingSkills && (
                <p className="empty-state-desc">Scanning skills...</p>
              )}
              {skillsError && (
                <div className="banner banner--error" style={{ margin: 0 }}>
                  <span>{skillsError}</span>
                </div>
              )}

              {!loadingSkills && !skillsError && filteredSkills.length === 0 && (
                <p className="empty-state-desc">No matching skills found.</p>
              )}

              <div className="option-list">
                {filteredSkills.map((skill) => (
                  <button
                    key={`${skill.source}:${skill.name}:${skill.path}`}
                    type="button"
                    className="option-item"
                    onClick={() => insertSkill(skill)}
                  >
                    <div className="option-main">
                      <span className="option-name mono">/{skill.name}</span>
                      {skill.description && (
                        <span className="option-desc">{skill.description}</span>
                      )}
                      {skill.modelBinding &&
                        skill.modelBinding.mode !== "inherit" && (
                          <span className="ext-badge">
                            {formatModelBindingSummary(skill.modelBinding)}
                          </span>
                        )}
                    </div>
                    <span className="project-tag">{skill.source}</span>
                  </button>
                ))}
              </div>
            </div>
          </div>
        </div>
      )}

      {actionsSheetOpen && (
        <div
          className="sheet-backdrop"
          onClick={(e) => {
            if (e.target === e.currentTarget && !actionBusy) {
              setActionsSheetOpen(false);
            }
          }}
        >
          <div className="sheet" role="dialog" aria-label="Session actions">
            <div className="sheet-handle" />
            <div className="sheet-header">
              <h3 className="sheet-title">Session actions</h3>
              <button
                type="button"
                className="icon-btn"
                aria-label="Close"
                disabled={actionBusy}
                onClick={() => setActionsSheetOpen(false)}
              >
                ×
              </button>
            </div>

            {actionError && (
              <div className="banner banner--error sheet-banner" role="alert">
                <span>{actionError}</span>
                <button
                  type="button"
                  className="banner-dismiss"
                  aria-label="Dismiss error"
                  onClick={() => setActionError(null)}
                >
                  ×
                </button>
              </div>
            )}

            {actionNotice && (
              <div className="banner banner--info sheet-banner" role="status">
                <span>{actionNotice}</span>
                <button
                  type="button"
                  className="banner-dismiss"
                  aria-label="Dismiss notification"
                  onClick={() => setActionNotice(null)}
                >
                  ×
                </button>
              </div>
            )}

            <div className="sheet-body">
              <div className="action-section">
                <button
                  type="button"
                  className={`btn action-full-btn ${
                    pinned ? "btn--pinned" : ""
                  }`}
                  disabled={actionBusy}
                  onClick={() => void handleTogglePin(true)}
                >
                  <span>
                    {pinned ? "📌 Unpin session" : "📌 Pin session to top"}
                  </span>
                </button>
                {canSendPrompt && !hasActiveWorkflow && (
                  <button
                    type="button"
                    className="btn action-full-btn"
                    disabled={actionBusy}
                    onClick={() => {
                      setActionsSheetOpen(false);
                      onOpenRunWorkflow(session.id);
                    }}
                  >
                    <span>▶ Run Workflow from this session</span>
                  </button>
                )}
              </div>

              <div className="action-section">
                <div className="action-section-head">
                  <span className="field-label">Rename session</span>
                  <span
                    className={`char-counter ${
                      renameTooLong ? "char-counter--error" : ""
                    }`}
                  >
                    {renameCharCount}/{MAX_SESSION_TITLE_CHARS}
                  </span>
                </div>
                <input
                  type="text"
                  className="text-input"
                  placeholder="Enter new title (leave blank to restore original)..."
                  value={renameDraft}
                  disabled={actionBusy}
                  onCompositionStart={() => {
                    renameComposingRef.current = true;
                  }}
                  onCompositionEnd={() => {
                    renameComposingRef.current = false;
                  }}
                  onBlur={() => {
                    renameComposingRef.current = false;
                  }}
                  onKeyDown={handleRenameKeyDown}
                  onChange={(e) => setRenameDraft(e.target.value)}
                  aria-label="Session title"
                />
                <div className="action-btn-row">
                  <button
                    type="button"
                    className="btn btn--primary"
                    disabled={actionBusy || renameTooLong}
                    onClick={() => void handleSaveTitle()}
                  >
                    {actionBusy ? "Saving..." : "Save title"}
                  </button>
                  <button
                    type="button"
                    className="btn"
                    disabled={actionBusy}
                    onClick={() => void handleSaveTitle("")}
                  >
                    Restore original
                  </button>
                </div>
              </div>

              <div className="action-section" ref={lifecycleSectionRef}>
                <div className="action-section-head">
                  <span className="field-label">Session lifecycle</span>
                  <button
                    type="button"
                    className="inline-link-btn"
                    disabled={actionBusy}
                    onClick={() => void handleSelectLifecycle("")}
                  >
                    Reset to default
                  </button>
                </div>
                <div className="lifecycle-grid">
                  {SESSION_LIFECYCLE_ORDER.map((lc) => {
                    const selected = session.lifecycleState === lc;
                    return (
                      <button
                        key={lc}
                        type="button"
                        className={`lifecycle-option-btn ${
                          selected ? "lifecycle-option-btn--active" : ""
                        }`}
                        aria-pressed={selected}
                        disabled={actionBusy}
                        onClick={() => void handleSelectLifecycle(lc)}
                      >
                        <span>{getLifecycleLabel(lc)}</span>
                        {selected && <span aria-hidden="true">✓</span>}
                      </button>
                    );
                  })}
                </div>
              </div>

              <div className="action-section" ref={labelsSectionRef}>
                <div className="action-section-head">
                  <span className="field-label">Session labels</span>
                  <span className="char-counter">
                    {sessionLabels.length}/{MAX_LABELS_PER_SESSION}
                  </span>
                </div>

                {labels.length === 0 ? (
                  <p className="empty-state-desc">
                    No labels yet. Create one below.
                  </p>
                ) : (
                  <div className="option-list">
                    {labels.map((label) => {
                      const assigned = session.labelIds.includes(label.id);
                      const atLimit =
                        !assigned &&
                        session.labelIds.length >= MAX_LABELS_PER_SESSION;
                      return (
                        <button
                          key={label.id}
                          type="button"
                          className={`option-item label-picker-row ${
                            assigned ? "option-item--selected" : ""
                          }`}
                          aria-pressed={assigned}
                          disabled={actionBusy || atLimit}
                          onClick={() => void handleToggleLabel(label.id)}
                        >
                          <span
                            className={`label-chip ${getLabelColorClass(label.color)}`}
                          >
                            <span className="label-dot" aria-hidden="true" />
                            <span>{label.name}</span>
                          </span>
                          <span className="label-picker-check">
                            {assigned ? "✓" : atLimit ? "Max" : ""}
                          </span>
                        </button>
                      );
                    })}
                  </div>
                )}

                {!quickLabelOpen ? (
                  <button
                    type="button"
                    className="btn action-full-btn"
                    disabled={actionBusy}
                    onClick={() => {
                      setQuickLabelOpen(true);
                      setActionError(null);
                    }}
                  >
                    + Create new label
                  </button>
                ) : (
                  <div className="quick-label-card">
                    <div className="action-section-head">
                      <span className="field-label">Quick create label</span>
                      <span
                        className={`char-counter ${
                          quickLabelTooLong ? "char-counter--error" : ""
                        }`}
                      >
                        {quickLabelCharCount}/{MAX_LABEL_NAME_CHARS}
                      </span>
                    </div>
                    <input
                      type="text"
                      className="text-input"
                      placeholder="New label name..."
                      value={quickLabelName}
                      disabled={actionBusy}
                      onCompositionStart={() => {
                        quickLabelComposingRef.current = true;
                      }}
                      onCompositionEnd={() => {
                        quickLabelComposingRef.current = false;
                      }}
                      onBlur={() => {
                        quickLabelComposingRef.current = false;
                      }}
                      onKeyDown={handleQuickLabelKeyDown}
                      onChange={(e) => setQuickLabelName(e.target.value)}
                      aria-label="New label name"
                    />
                    <LabelColorPicker
                      value={quickLabelColor}
                      allowAuto
                      disabled={actionBusy}
                      onChange={setQuickLabelColor}
                    />
                    <div className="action-btn-row">
                      <button
                        type="button"
                        className="btn btn--primary"
                        disabled={
                          actionBusy ||
                          quickLabelTrimmed.length === 0 ||
                          quickLabelTooLong
                        }
                        onClick={() => void handleQuickCreateLabel()}
                      >
                        Create label
                      </button>
                      <button
                        type="button"
                        className="btn"
                        disabled={actionBusy}
                        onClick={() => {
                          setQuickLabelOpen(false);
                          setQuickLabelName("");
                          setQuickLabelColor(null);
                        }}
                      >
                        Cancel
                      </button>
                    </div>
                  </div>
                )}
              </div>

              <div className="action-section" ref={groupSectionRef}>
                <div className="action-section-head">
                  <span className="field-label">Session group</span>
                  {effectiveGroup && (
                    <span className="group-tag">◈ {effectiveGroup.name}</span>
                  )}
                </div>

                {isSubSession && (
                  <p className="setting-hint">
                    Sub-sessions share the group of root session "
                    {sessionDisplayTitle(rootSession)}". Changing it below
                    updates the root session.
                  </p>
                )}

                <div className="option-list">
                  <button
                    type="button"
                    className={`option-item ${
                      rootSession.groupId.trim() === ""
                        ? "option-item--selected"
                        : ""
                    }`}
                    aria-pressed={rootSession.groupId.trim() === ""}
                    disabled={actionBusy || rootSession.groupId.trim() === ""}
                    onClick={() => void handleSelectGroup("")}
                  >
                    <span className="option-name">No group</span>
                    {rootSession.groupId.trim() === "" && (
                      <span className="label-picker-check">✓</span>
                    )}
                  </button>

                  {eligibleGroups.map((grp) => {
                    const assigned = rootSession.groupId.trim() === grp.id;
                    return (
                      <button
                        key={grp.id}
                        type="button"
                        className={`option-item ${
                          assigned ? "option-item--selected" : ""
                        }`}
                        aria-pressed={assigned}
                        disabled={actionBusy || assigned}
                        onClick={() => void handleSelectGroup(grp.id)}
                      >
                        <span className="group-tag">
                          <span aria-hidden="true">◈</span>
                          <span>{grp.name}</span>
                        </span>
                        <span className="label-picker-check">
                          {assigned ? "✓" : ""}
                        </span>
                      </button>
                    );
                  })}
                </div>

                {eligibleGroups.length === 0 && (
                  <p className="empty-state-desc">
                    This project has no groups yet. You can create groups in
                    Settings → Manage Groups.
                  </p>
                )}
              </div>

              <div className="action-section" ref={hierarchySectionRef}>
                <span className="field-label">Sub-sessions &amp; Parent</span>

                <button
                  type="button"
                  className="btn action-full-btn"
                  disabled={actionBusy || !canCreateSubSession}
                  onClick={() => {
                    setActionsSheetOpen(false);
                    onOpenSubSession(rootSession);
                  }}
                >
                  + Create new sub-session
                </button>
                {isSubSession && canCreateSubSession && (
                  <p className="setting-hint">
                    Will create a new sub-session under root session "
                    {sessionDisplayTitle(rootSession)}" (max 1 level).
                  </p>
                )}

                {session.parentSessionId.trim().length > 0 ? (
                  <div className="quick-label-card">
                    <span className="field-label">
                      Sub-session of{" "}
                      <strong>
                        {parentSession
                          ? sessionDisplayTitle(parentSession)
                          : session.parentSessionId}
                      </strong>
                    </span>
                    <div className="action-btn-row">
                      {parentSession && (
                        <button
                          type="button"
                          className="btn"
                          disabled={actionBusy}
                          onClick={() => {
                            setActionsSheetOpen(false);
                            onSelectSession(parentSession.id);
                          }}
                        >
                          Open parent session
                        </button>
                      )}
                      <button
                        type="button"
                        className="btn btn--danger"
                        disabled={actionBusy}
                        onClick={() => void handleSetParent("")}
                      >
                        Detach from parent
                      </button>
                    </div>
                  </div>
                ) : childSessions.length > 0 ? (
                  <>
                    <p className="setting-hint">
                      This session has {childSessions.length} sub-sessions
                      (cannot attach to another parent — max 1 level).
                    </p>
                    <div className="option-list">
                      {childSessions.map((child) => (
                        <button
                          key={child.id}
                          type="button"
                          className="option-item"
                          disabled={actionBusy}
                          onClick={() => {
                            setActionsSheetOpen(false);
                            onSelectSession(child.id);
                          }}
                        >
                          <div className="option-main">
                            <span className="option-name">
                              {child.branchOrigin ? "⑂ " : "↳ "}
                              {sessionDisplayTitle(child)}
                            </span>
                            {child.projectName && (
                              <span className="option-desc">
                                {child.projectName}
                              </span>
                            )}
                          </div>
                          <span className="project-tag">Open →</span>
                        </button>
                      ))}
                    </div>
                  </>
                ) : parentCandidates.length === 0 ? (
                  <p className="empty-state-desc">
                    No other root sessions available to attach as parent.
                  </p>
                ) : !parentPickerOpen ? (
                  <button
                    type="button"
                    className="btn action-full-btn"
                    disabled={actionBusy}
                    onClick={() => {
                      setParentSearch("");
                      setParentPickerOpen(true);
                    }}
                  >
                    Attach to parent session...
                  </button>
                ) : (
                  <div className="quick-label-card">
                    <div className="action-section-head">
                      <span className="field-label">Select parent session (1 level)</span>
                      <button
                        type="button"
                        className="inline-link-btn"
                        disabled={actionBusy}
                        onClick={() => {
                          setParentPickerOpen(false);
                          setParentSearch("");
                        }}
                      >
                        Close
                      </button>
                    </div>
                    <input
                      type="search"
                      className="text-input"
                      placeholder="Search root sessions..."
                      value={parentSearch}
                      disabled={actionBusy}
                      onChange={(e) => setParentSearch(e.target.value)}
                      aria-label="Search parent sessions"
                    />
                    {filteredParentCandidates.length === 0 ? (
                      <p className="empty-state-desc">
                        No matching root sessions found.
                      </p>
                    ) : (
                      <div className="option-list option-list--compact">
                        {filteredParentCandidates.map((cand) => (
                          <button
                            key={cand.id}
                            type="button"
                            className="option-item"
                            disabled={actionBusy}
                            onClick={() => void handleSetParent(cand.id)}
                          >
                            <div className="option-main">
                              <span className="option-name">
                                {sessionDisplayTitle(cand)}
                              </span>
                              {cand.projectName && (
                                <span className="option-desc">
                                  {cand.projectName}
                                </span>
                              )}
                            </div>
                            <span className="project-tag">Select</span>
                          </button>
                        ))}
                      </div>
                    )}
                  </div>
                )}
              </div>

              <div className="action-section" ref={projectSectionRef}>
                <span className="field-label">Move project</span>
                {hasActiveWorkflow ? (
                  <p className="setting-hint setting-hint--warn">
                    This session has an active workflow — finish or cancel it
                    before moving projects.
                  </p>
                ) : (
                  isBusyActive && (
                    <p className="setting-hint setting-hint--warn">
                      This session is running or awaiting approval — stop it
                      before moving projects.
                    </p>
                  )
                )}
                {projects.length === 0 ? (
                  <p className="empty-state-desc">
                    No projects available in the workspace.
                  </p>
                ) : (
                  <div className="option-list">
                    {projects.map((proj) => {
                      const currentWs = normalizePathForCompare(
                        session.workspacePath
                      );
                      const projWs = normalizePathForCompare(proj.path);
                      const isCurrent =
                        (currentWs.length > 0 && currentWs === projWs) ||
                        (currentWs.length === 0 &&
                          session.projectName.trim().toLowerCase() ===
                            proj.name.trim().toLowerCase());
                      return (
                        <button
                          key={proj.id || proj.path}
                          type="button"
                          className={`option-item ${
                            isCurrent ? "option-item--selected" : ""
                          }`}
                          disabled={
                            actionBusy ||
                            isCurrent ||
                            isBusyActive ||
                            hasActiveWorkflow
                          }
                          onClick={() => void handleMoveProject(proj)}
                        >
                          <div className="option-main">
                            <span className="option-name">
                              {proj.name || proj.path}
                            </span>
                            <span className="option-desc mono">{proj.path}</span>
                          </div>
                          {isCurrent && (
                            <span className="project-tag">Current</span>
                          )}
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>

              <div className="action-section action-section--danger" ref={deleteSectionRef}>
                <span className="field-label">Delete / Hide session</span>
                <p className="setting-hint">
                  The session will be hidden from Agent Desk (Desktop &amp;
                  Mobile). Original Antigravity data and project files on disk
                  are preserved.
                </p>
                {hasActiveWorkflow ? (
                  <p className="setting-hint setting-hint--warn">
                    This session has an active workflow — finish or cancel it
                    before deleting.
                  </p>
                ) : (
                  isBusyActive && (
                    <p className="setting-hint setting-hint--warn">
                      This session is running or awaiting approval — stop it
                      before deleting.
                    </p>
                  )
                )}

                {!deleteConfirmOpen ? (
                  <button
                    type="button"
                    className="btn btn--danger action-full-btn"
                    disabled={actionBusy || isBusyActive || hasActiveWorkflow}
                    onClick={() => {
                      setActionError(null);
                      setDeleteConfirmOpen(true);
                    }}
                  >
                    Remove session from list
                  </button>
                ) : (
                  <div className="inline-confirm-box" role="alertdialog" aria-label="Confirm session deletion">
                    <span className="inline-confirm-title">
                      Hide session "{headerTitle}"?
                    </span>
                    <div className="action-btn-row">
                      <button
                        type="button"
                        className="btn btn--danger"
                        disabled={actionBusy}
                        onClick={() => void handleConfirmDeleteSession()}
                      >
                        {actionBusy ? "Deleting..." : "Confirm delete"}
                      </button>
                      <button
                        type="button"
                        className="btn"
                        disabled={actionBusy}
                        onClick={() => setDeleteConfirmOpen(false)}
                      >
                        Cancel
                      </button>
                    </div>
                  </div>
                )}
              </div>
            </div>
          </div>
        </div>
      )}

      {branchTargetMsg && (
        <div
          className="sheet-backdrop"
          onClick={(e) => {
            if (e.target === e.currentTarget && !branchSubmitting) {
              closeBranchSheet();
            }
          }}
        >
          <div className="sheet" role="dialog" aria-label="Branch conversation">
            <div className="sheet-handle" />
            <div className="sheet-header">
              <h3 className="sheet-title">Branch conversation</h3>
              <button
                type="button"
                className="icon-btn"
                aria-label="Close"
                disabled={branchSubmitting}
                onClick={closeBranchSheet}
              >
                ×
              </button>
            </div>

            <div className="sheet-body">
              {branchDisplayedError && (
                <div className="banner banner--error" style={{ margin: 0 }} role="alert">
                  <span>{branchDisplayedError}</span>
                </div>
              )}

              <div className="branch-preview-card">
                <div className="branch-preview-meta">
                  <span className="branch-badge">
                    ⑂ Step #{branchTargetMsg.stepIndex}
                  </span>
                  <span className="detail-header-hint">
                    {(() => {
                      const count = messages.filter(
                        (m) => m.stepIndex <= branchTargetMsg.stepIndex
                      ).length;
                      return hasMore
                        ? `At least ${count} context messages`
                        : `${count} context messages`;
                    })()}
                  </span>
                </div>
                <p className="branch-preview-snippet">
                  {branchPreviewSnippet(branchTargetMsg)}
                </p>
                <p className="detail-header-hint" style={{ margin: 0 }}>
                  The new branch keeps context up to this step, runs with
                  Antigravity, and attaches as a sub-session of "
                  {sessionDisplayTitle(rootSession)}".
                </p>
              </div>

              {availableModels.length > 0 && (
                <div className="field-group">
                  <label className="field-label" htmlFor="branch-model-select">
                    Model for new branch (optional)
                  </label>
                  <select
                    id="branch-model-select"
                    className="select-input"
                    value={branchModel}
                    onChange={(e) => setBranchModel(e.target.value)}
                    disabled={branchSubmitting}
                  >
                    <option value="">
                      Default{defaultModelId ? ` (${defaultModelId})` : ""}
                    </option>
                    {availableModels.map((m) => (
                      <option key={m.id} value={m.id}>
                        {m.name}
                      </option>
                    ))}
                  </select>
                </div>
              )}

              <div
                className="field-group"
                onDragOver={handleBranchDragOver}
                onDrop={handleBranchDrop}
              >
                <label className="field-label" htmlFor="branch-prompt-input">
                  Prompt for new branch
                </label>
                <AttachmentStrip
                  items={branchAttItems}
                  sessionId={session.id}
                  workspacePath={session.workspacePath}
                  disabled={branchSubmitting}
                  onRemove={branchAtt.removeAttachment}
                  onRetry={(clientId) => void branchAtt.retryAttachment(clientId)}
                  onPreviewImage={openPreviewForAttachment}
                />
                {branchMention.isOpen && (
                  <FileMentionPicker
                    files={branchMention.files}
                    loading={branchMention.loading}
                    error={branchMention.error}
                    truncated={branchMention.truncated}
                    selectedIndex={branchMention.selectedIndex}
                    query={branchMention.query?.query}
                    onSelect={() => {
                      const selection = branchMention.confirmSelection(branchPrompt);
                      branchMention.dismiss();
                      if (selection) {
                        branchAtt.addWorkspaceFile(selection.entry);
                        setBranchPrompt(selection.text);
                        window.requestAnimationFrame(() => {
                          const el = branchTextareaRef.current;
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
                    disabled={branchSubmitting}
                    title="Attach images or files"
                    onClick={() => branchFileInputRef.current?.click()}
                  >
                    <span>📎 Image/File</span>
                  </button>
                  <button
                    type="button"
                    className="composer-pill"
                    disabled={branchSubmitting}
                    title="Insert workspace file reference (@)"
                    onClick={insertBranchAtTrigger}
                  >
                    <span>@ File</span>
                  </button>
                  <input
                    ref={branchFileInputRef}
                    type="file"
                    accept={COMPOSER_FILE_ACCEPT}
                    multiple
                    hidden
                    onChange={(e) => {
                      const files = e.target.files;
                      e.target.value = "";
                      void handleBranchFilesPicked(files);
                    }}
                  />
                </div>
                <textarea
                  id="branch-prompt-input"
                  ref={branchTextareaRef}
                  className="text-area"
                  rows={4}
                  placeholder="Describe the new direction to explore from this step..."
                  value={branchPrompt}
                  disabled={branchSubmitting}
                  onCompositionStart={() => {
                    branchComposingRef.current = true;
                  }}
                  onCompositionEnd={() => {
                    branchComposingRef.current = false;
                  }}
                  onBlur={() => {
                    branchComposingRef.current = false;
                  }}
                  onKeyDown={handleBranchKeyDown}
                  onChange={(e) => {
                    const next = e.target.value;
                    setBranchPrompt(next);
                    branchMention.syncCursor(next, e.target.selectionStart ?? next.length);
                  }}
                  onSelect={syncBranchMention}
                  onKeyUp={syncBranchMention}
                  onClick={syncBranchMention}
                  onPaste={handleBranchPaste}
                />
              </div>

              <div className="action-btn-row">
                <button
                  type="button"
                  className="btn"
                  disabled={branchSubmitting}
                  onClick={closeBranchSheet}
                >
                  Cancel
                </button>
                <button
                  type="button"
                  className="btn btn--primary"
                  disabled={
                    branchSubmitting ||
                    (branchPrompt.trim().length === 0 &&
                      branchAtt.readyAttachments.length === 0) ||
                    branchAttItems.some((i) => i.status !== "ready")
                  }
                  onClick={() => void handleSubmitBranch()}
                >
                  {branchSubmitting ? "Branching..." : "Create new branch"}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}

      <ImageLightboxModal
        image={lightboxImage}
        onClose={() => setLightboxImage(null)}
      />
    </>
  );
}
