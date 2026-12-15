export interface AppInfo {
  name: string;
  version: string;
  defaultDataDirName: string;
}

export type AgentType =
  | "antigravity"
  | "opencode"
  | "codex"
  | "cline"
  | "cursor"
  | "devin"
  | (string & {});

export type SessionStatus =
  | "running"
  | "waiting_permission"
  | "idle"
  | "error";

export type SessionLifecycleState =
  | "active"
  | "on_hold"
  | "complete"
  | "dropped";

export const LABEL_COLORS = [
  "blue",
  "red",
  "purple",
  "amber",
  "green",
  "teal",
  "pink",
  "slate",
] as const;

export type LabelColor = (typeof LABEL_COLORS)[number];

export const MAX_SESSION_TITLE_CHARS = 200;
export const MAX_LABEL_NAME_CHARS = 32;
export const MAX_LABELS_PER_SESSION = 10;

export interface SessionLabel {
  id: string;
  name: string;
  color: string;
}

export const SESSION_LIFECYCLE_ORDER: readonly SessionLifecycleState[] = [
  "active",
  "on_hold",
  "complete",
  "dropped",
] as const;

export const LIFECYCLE_LABELS: Record<SessionLifecycleState, string> = {
  active: "Đang làm",
  on_hold: "Tạm dừng",
  complete: "Hoàn tất",
  dropped: "Đã hủy",
};

export const LABEL_COLOR_NAMES: Record<LabelColor, string> = {
  blue: "Xanh dương",
  red: "Đỏ",
  purple: "Tím",
  amber: "Hổ phách",
  green: "Xanh lá",
  teal: "Xanh ngọc",
  pink: "Hồng",
  slate: "Xám",
};

export function normalizeLabelColor(color: string | undefined | null): LabelColor {
  const normalized = (color ?? "").trim().toLowerCase();
  if ((LABEL_COLORS as readonly string[]).includes(normalized)) {
    return normalized as LabelColor;
  }
  return "slate";
}

export function getLabelColorClass(color: string | undefined | null): string {
  return `label-color-${normalizeLabelColor(color)}`;
}

export function getLifecycleLabel(
  state: SessionLifecycleState | string | undefined | null
): string {
  switch (state) {
    case "active":
    case "on_hold":
    case "complete":
    case "dropped":
      return LIFECYCLE_LABELS[state];
    default:
      return LIFECYCLE_LABELS.active;
  }
}

export function isSessionPinned(session: Pick<Session, "pinnedAt">): boolean {
  return session.pinnedAt !== null && session.pinnedAt !== undefined;
}

export function resolveSessionLabels(
  labelIds: readonly string[] | undefined,
  labelsById: ReadonlyMap<string, SessionLabel>
): SessionLabel[] {
  if (!labelIds || labelIds.length === 0 || labelsById.size === 0) {
    return [];
  }
  const seen = new Set<string>();
  const resolved: SessionLabel[] = [];
  for (const id of labelIds) {
    if (!id || seen.has(id)) continue;
    const found = labelsById.get(id);
    if (!found) continue;
    seen.add(id);
    resolved.push(found);
  }
  return resolved;
}

export function countUnicodeChars(text: string): number {
  return Array.from(text).length;
}

export interface Project {
  id: string;
  name: string;
  path: string;
  nodeId: string;
  source: string;
  createdAt: number;
}

export interface PromptAttachment {
  id: string;
  kind: string;
  name: string;
  relPath: string;
  mimeType: string;
  sizeBytes: number;
  isImage: boolean;
}

export interface Session {
  id: string;
  nodeId: string;
  agentType: AgentType;
  workspacePath: string;
  projectName: string;
  title: string;
  status: SessionStatus;
  summary: string;
  activity: string;
  parentSessionId: string;
  labelIds: string[];
  groupId: string;
  pinnedAt: number | null;
  lifecycleState: SessionLifecycleState;
  model: string;
  isMultiAgent: boolean;
  lastCompletedAt: number | null;
  updatedAt: number;
}

export interface ChatMessage {
  id: string;
  sessionId: string;
  stepIndex: number;
  role: string;
  content: string;
  attachments: PromptAttachment[];
  thinking: string;
  toolName: string;
  toolArgs: string;
  agentType: AgentType | null;
  model: string;
  isBranchContext: boolean;
  createdAt: number;
}

export interface AskQuestionItem {
  question: string;
  options: string[];
  isMultiSelect: boolean;
}

export interface AskQuestionAnswer {
  question: string;
  selectedOptions: string[];
  customText: string;
  skipped: boolean;
}

export type AutoApproveScope = "global" | "project" | "session";

export interface AutoApproveConfig {
  global: boolean;
  projects: Record<string, boolean>;
  sessions: Record<string, boolean>;
}

export interface PendingPermissionInfo {
  id: string;
  sessionId: string;
  toolName: string;
  summary: string;
  argsJson: string;
  createdAt: number;
  questions?: AskQuestionItem[];
}

export interface AgentModelInfo {
  id: string;
  name: string;
  isDefault: boolean;
}

export interface ServerStreamingTurn {
  sessionId: string;
  userPrompt: string;
  assistantText: string;
  thoughtText: string;
  startedAt: number;
}

export interface SkillInfo {
  name: string;
  description: string;
  source: string;
  path: string;
  workspacePath: string;
}

export type AccessUrlKind = "tailscale" | "lan" | "bonjour" | "local";

export interface AccessEndpoint {
  kind: AccessUrlKind;
  label: string;
  url: string;
}

export type DiffFileStatus =
  | "modified"
  | "added"
  | "deleted"
  | "renamed"
  | "untracked";

export type DiffLineType = "context" | "add" | "del";

export interface DiffLine {
  type: DiffLineType;
  oldLine: number;
  newLine: number;
  content: string;
}

export interface DiffHunk {
  header: string;
  lines: DiffLine[];
}

export interface DiffFileSummary {
  path: string;
  oldPath: string;
  status: DiffFileStatus;
  additions: number;
  deletions: number;
  isBinary: boolean;
  touchedByTask: boolean;
}

export type DiffSource = "none" | "working_tree" | "committed";

export interface DiffCommitRange {
  baseRef: string;
  endRef: string;
}

export interface SessionDiffSummary {
  sessionId: string;
  workspacePath: string;
  repoRoot: string;
  branch: string;
  source: DiffSource;
  committedRange: DiffCommitRange | null;
  isGitRepo: boolean;
  hasTaskFilter: boolean;
  totalFiles: number;
  truncated: boolean;
  totalAdditions: number;
  totalDeletions: number;
  files: DiffFileSummary[];
}

export interface SessionFileDiff {
  path: string;
  oldPath: string;
  status: DiffFileStatus;
  isBinary: boolean;
  truncated: boolean;
  additions: number;
  deletions: number;
  hunks: DiffHunk[];
}

export type AcpUpdateKind =
  | "agentMessageChunk"
  | "agentThoughtChunk"
  | "toolActivity"
  | "otherSummary";

export type AcpEvent =
  | {
      kind: "sessionCreated";
      data: {
        sessionId: string;
        workspacePath: string;
        projectName: string;
        prompt: string;
      };
    }
  | {
      kind: "sessionCreateFailed";
      data: {
        workspacePath: string;
        prompt: string;
        error: string;
      };
    }
  | {
      kind: "turnStarted";
      data: {
        sessionId: string;
        prompt: string;
      };
    }
  | {
      kind: "update";
      data: {
        sessionId: string;
        kind: AcpUpdateKind;
        text: string;
      };
    }
  | {
      kind: "permissionRequested";
      data: PendingPermissionInfo;
    }
  | {
      kind: "permissionResolved";
      data: {
        permId: string;
        sessionId: string;
      };
    }
  | {
      kind: "turnCompleted";
      data: {
        sessionId: string;
        cancelled: boolean;
        error: string | null;
      };
    }
  | {
      kind: "modelsDiscovered";
      data: {
        sessionId: string | null;
        models: AgentModelInfo[];
        currentModelId: string | null;
      };
    }
  | {
      kind: "processExited";
      data: {
        reason: string;
      };
    };

export type WsServerMessage =
  | {
      type: "hello";
      app: AppInfo;
      pendingPermissions: PendingPermissionInfo[];
      streamingTurns: ServerStreamingTurn[];
      availableModels: AgentModelInfo[];
      defaultModelId: string | null;
      sessionErrors: Record<string, string>;
      keepAwake?: boolean;
      remoteIntercept: boolean;
      autoApprove: AutoApproveConfig;
    }
  | {
      type: "acpEvent";
      event: AcpEvent;
    }
  | {
      type: "keepAwakeChanged";
      keepAwake: boolean;
    }
  | {
      type: "remoteInterceptChanged";
      remoteIntercept: boolean;
    }
  | {
      type: "autoApproveChanged";
      autoApprove: AutoApproveConfig;
    }
  | {
      type: "resync";
    };

export interface HealthResponse {
  ok: boolean;
  app: AppInfo;
  authRequired: boolean;
}

export interface StateResponse {
  app: AppInfo;
  sessions: Session[];
  projects: Project[];
  labels: SessionLabel[];
  pendingPermissions: PendingPermissionInfo[];
  streamingTurns: ServerStreamingTurn[];
  availableModels: AgentModelInfo[];
  defaultModelId: string | null;
  sessionErrors: Record<string, string>;
  warnings: string[];
  keepAwake: boolean;
  remoteIntercept: boolean;
  autoApprove: AutoApproveConfig;
  pushSupported: boolean;
  accessUrls: AccessEndpoint[];
}

export interface LabelsResponse {
  labels: SessionLabel[];
}

export interface DeleteSessionResponse {
  ok: boolean;
  deletedSessionId: string;
}

export interface SkillsResponse {
  skills: SkillInfo[];
}

export interface MessagesResponse {
  session: Session;
  messages: ChatMessage[];
  hasMore: boolean;
  nextBeforeStep: number | null;
}

export interface KeepAwakeResponse {
  keepAwake: boolean;
}

export interface RemoteInterceptResponse {
  remoteIntercept: boolean;
}

export interface AutoApproveResponse {
  autoApprove: AutoApproveConfig;
}

export interface VapidPublicKeyResponse {
  publicKey: string;
}

export interface PushSubscriptionPayload {
  endpoint: string;
  keys: {
    p256dh: string;
    auth: string;
  };
  userAgent?: string;
  createdAt?: string;
}

export interface PushTestResponse {
  ok: boolean;
  sent: number;
  error?: string;
}

export interface AcceptedResponse {
  accepted: boolean;
}

export interface OkResponse {
  ok: boolean;
}

export type WsConnectionStatus =
  | "connecting"
  | "connected"
  | "reconnecting"
  | "disconnected";
