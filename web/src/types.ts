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
export const MAX_GROUP_NAME_CHARS = 48;
export const MAX_WORKFLOW_NAME_CHARS = 120;
export const MAX_WORKFLOW_STEP_TITLE_CHARS = 120;
export const MAX_FEATURE_TITLE_CHARS = 160;
export const MAX_TASK_TITLE_CHARS = 160;

export interface SessionLabel {
  id: string;
  name: string;
  color: string;
}

export interface SessionGroup {
  id: string;
  projectId: string;
  name: string;
}

export interface SessionBranchOrigin {
  sourceSessionId: string;
  sourceSessionTitle: string;
  sourceStepIndex: number;
  snapshotCount: number;
  createdAt: number;
}

export const SESSION_LIFECYCLE_ORDER: readonly SessionLifecycleState[] = [
  "active",
  "on_hold",
  "complete",
  "dropped",
] as const;

export const LIFECYCLE_LABELS: Record<SessionLifecycleState, string> = {
  active: "Active",
  on_hold: "On hold",
  complete: "Complete",
  dropped: "Dropped",
};

export const LABEL_COLOR_NAMES: Record<LabelColor, string> = {
  blue: "Blue",
  red: "Red",
  purple: "Purple",
  amber: "Amber",
  green: "Green",
  teal: "Teal",
  pink: "Pink",
  slate: "Slate",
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
      return "Unset";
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

export function normalizePathForCompare(raw: string): string {
  const trimmed = raw.trim();
  if (trimmed === "/") return "/";
  return trimmed.replace(/\/+$/, "").toLowerCase();
}

export function normalizeProjectKey(name: string): string {
  return name.trim().toLowerCase();
}

export function sessionDisplayTitle(
  session: Pick<Session, "id" | "title" | "summary">
): string {
  return (
    session.title.trim() ||
    session.summary.trim() ||
    `Session ${session.id.slice(0, 8)}`
  );
}

export function sessionBelongsToProject(
  session: Pick<Session, "workspacePath" | "projectName">,
  project: Pick<Project, "path" | "name">
): boolean {
  const sessWs = normalizePathForCompare(session.workspacePath);
  const projWs = normalizePathForCompare(project.path);
  if (sessWs.length > 0 && projWs.length > 0) {
    return sessWs === projWs;
  }
  const sessName = normalizeProjectKey(session.projectName);
  const projName = normalizeProjectKey(project.name);
  return sessName.length > 0 && projName.length > 0 && sessName === projName;
}

export function sortSessionGroups(
  groups: readonly SessionGroup[]
): SessionGroup[] {
  return [...groups].sort(
    (a, b) =>
      a.name.localeCompare(b.name, undefined, { sensitivity: "base" }) ||
      a.name.localeCompare(b.name) ||
      a.id.localeCompare(b.id)
  );
}

export function groupsForProjectName(
  groups: readonly SessionGroup[],
  projects: readonly Project[],
  projectName: string
): SessionGroup[] {
  const targetKey = normalizeProjectKey(projectName);
  if (!targetKey) return [];
  const matchingProjectIds = new Set(
    projects
      .filter((p) => normalizeProjectKey(p.name) === targetKey)
      .map((p) => p.id.trim())
      .filter(Boolean)
  );
  const inferredId = `inferred:${targetKey}`;
  return sortSessionGroups(
    groups.filter((g) => {
      const pid = g.projectId.trim();
      return (
        matchingProjectIds.has(pid) ||
        (matchingProjectIds.size === 0 && pid === inferredId)
      );
    })
  );
}

export function groupsForSession(
  session: Pick<Session, "workspacePath" | "projectName">,
  groups: readonly SessionGroup[],
  projects: readonly Project[]
): SessionGroup[] {
  const matchingProjectIds = new Set(
    projects
      .filter((p) => sessionBelongsToProject(session, p))
      .map((p) => p.id.trim())
      .filter(Boolean)
  );
  if (matchingProjectIds.size > 0) {
    return sortSessionGroups(
      groups.filter((g) => matchingProjectIds.has(g.projectId.trim()))
    );
  }
  return groupsForProjectName(groups, projects, session.projectName);
}

export function resolveRootSession(
  sessionsById: ReadonlyMap<string, Session>,
  session: Session
): Session {
  const visited = new Set<string>([session.id]);
  let cur: Session = session;
  while (cur.parentSessionId.trim().length > 0) {
    const pid = cur.parentSessionId.trim();
    if (visited.has(pid)) break;
    const parent = sessionsById.get(pid);
    if (!parent) break;
    visited.add(pid);
    cur = parent;
  }
  return cur;
}

export function sessionMatchesGroup(
  session: Session,
  groupId: string,
  sessionsById: ReadonlyMap<string, Session>
): boolean {
  const root = resolveRootSession(sessionsById, session);
  return root.groupId.trim() === groupId;
}

export function formatBranchOriginBanner(origin: SessionBranchOrigin): string {
  const sourceTitle =
    origin.sourceSessionTitle.trim() ||
    origin.sourceSessionId.trim() ||
    "source session";
  return `Branched from ${sourceTitle} (step #${origin.sourceStepIndex}, ${origin.snapshotCount} messages)`;
}

export interface SpawnedSubagentRef {
  id: string;
  name: string;
  role?: string;
}

export interface SubagentInfo {
  id: string;
  parentId: string;
  name: string;
  role?: string;
  status: SessionStatus;
  summary?: string;
  activity?: string;
  nestingDepth?: number;
  hasPendingPermission?: boolean;
  parentStepIndex?: number;
  spawnOrder?: number;
  updatedAt: number;
}

export function isSubagentActive(
  sub: Pick<SubagentInfo, "status" | "hasPendingPermission">
): boolean {
  return (
    Boolean(sub.hasPendingPermission) ||
    sub.status === "running" ||
    sub.status === "waiting_permission"
  );
}

export function hasActiveSubagent(
  session: Pick<Session, "subagents">
): boolean {
  return Boolean(session.subagents?.some((sub) => isSubagentActive(sub)));
}

export function effectivePermissionSessionId(
  perm: Pick<PendingPermissionInfo, "sessionId" | "parentSessionId">
): string {
  const parentId = perm.parentSessionId?.trim() ?? "";
  return parentId.length > 0 ? parentId : perm.sessionId;
}

export function permissionBelongsToSession(
  perm: Pick<PendingPermissionInfo, "sessionId" | "parentSessionId">,
  sessionId: string
): boolean {
  const target = sessionId.trim();
  if (!target) return false;
  const parentId = perm.parentSessionId?.trim() ?? "";
  return perm.sessionId === target || parentId === target;
}

export interface Project {
  id: string;
  name: string;
  path: string;
  nodeId: string;
  source: string;
  gitAccountId?: string;
  remoteFullName?: string;
  createdAt: number;
}

export interface DirEntry {
  name: string;
  path: string;
  isGitRepo: boolean;
  imported: boolean;
}

export interface DirListing {
  path: string;
  parent: string;
  entries: DirEntry[];
}

export type ProjectCloneStatus = "cloning" | "done" | "failed";

export interface ProjectCloneJob {
  id: string;
  provider: string;
  gitAccountId?: string;
  remoteUrl: string;
  remoteFullName: string;
  targetPath: string;
  status: ProjectCloneStatus;
  error?: string;
  project?: Project | null;
  startedAt: number;
  finishedAt?: number | null;
}

export interface EditorInfo {
  id: string;
  name: string;
  supportsLineJump: boolean;
}

export interface EditorsSnapshot {
  localSupported: boolean;
  defaultEditor: string;
  editors: EditorInfo[];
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

export interface WorkspaceFileEntry {
  relPath: string;
  name: string;
  mimeType: string;
  sizeBytes: number;
  isImage: boolean;
}

export interface WorkspaceFilesResponse {
  files: WorkspaceFileEntry[];
  truncated?: boolean;
}

export type ContextUsageSource = "exact" | "estimated";

export interface SessionContextUsage {
  source: ContextUsageSource;
  inputTokens: number;
  outputTokens: number;
  reasoningTokens: number;
  cacheReadTokens: number;
  totalTokens: number;
  contextWindowLimit?: number;
  model?: string;
  updatedAtMs?: number;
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
  branchOrigin?: SessionBranchOrigin;
  subagents?: SubagentInfo[];
  waitingSubagents?: boolean;
  labelIds: string[];
  groupId: string;
  pinnedAt: number | null;
  lifecycleState: SessionLifecycleState | null;
  model: string;
  isMultiAgent: boolean;
  contextUsage?: SessionContextUsage;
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
  backendSessionId?: string;
  sourceStepIndex?: number;
  isBranchContext: boolean;
  spawnedSubagents?: SpawnedSubagentRef[];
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
  parentSessionId?: string;
  subagentName?: string;
}

export interface AgentModelInfo {
  id: string;
  name: string;
  provider?: string;
  isDefault: boolean;
}

export interface AgentModelCatalog {
  antigravity?: AgentModelInfo[];
  opencode?: AgentModelInfo[];
  codex?: AgentModelInfo[];
  cline?: AgentModelInfo[];
  cursor?: AgentModelInfo[];
  devin?: AgentModelInfo[];
  updatedAtMs?: number | null;
}

export type ModelDiscoverySource =
  | "none"
  | "cli"
  | "rpc"
  | "acp_session_probe"
  | "cache_file"
  | "cached";

export interface AgentDiscoveryStatus {
  agentType: AgentType;
  installed: boolean;
  binaryPath?: string | null;
  source: ModelDiscoverySource;
  lastError?: string | null;
  updatedAtMs?: number | null;
}

export type QuotaKind = "quota" | "usage_stats" | "unavailable";

export interface CodingAgentQuotaBucket {
  id: string;
  name: string;
  window?: string | null;
  remainingFraction: number;
  resetTime?: string | null;
  description?: string | null;
}

export interface CodingAgentQuotaGroup {
  name: string;
  description?: string | null;
  buckets: CodingAgentQuotaBucket[];
}

export interface CodingAgentUsageStats {
  periodDays: number;
  sessions: number;
  prompts: number;
  steps: number;
  inputTokens: number;
  outputTokens: number;
  reasoningTokens: number;
  cacheReadTokens: number;
  costUsd: number;
}

export interface CodingAgentQuota {
  kind: QuotaKind;
  summary?: string | null;
  description?: string | null;
  groups?: CodingAgentQuotaGroup[];
  usageStats?: CodingAgentUsageStats | null;
  updatedAtMs?: number | null;
  error?: string | null;
}

export interface CodingAgentSettings {
  defaultAgent: AgentType;
  disabledAgents?: AgentType[];
  defaultModels?: Record<string, string>;
}

export interface CodingAgentsSettingsResponse {
  settings: CodingAgentSettings;
  statuses: AgentDiscoveryStatus[];
  activeSessionCounts: Record<string, number>;
  quotas?: Record<string, CodingAgentQuota>;
}

export interface RefreshCodingAgentQuotasResponse {
  quotas: Record<string, CodingAgentQuota>;
}

export interface RefreshModelsResponse extends AgentModelCatalog {
  statuses?: AgentDiscoveryStatus[];
}

export type AcpToolStatus = "running" | "completed" | "failed";

export interface AcpToolUpdate {
  toolCallId?: string;
  toolName?: string;
  title?: string;
  status?: AcpToolStatus;
  args?: string;
  output?: string;
  outputAppend?: boolean;
}

export interface StreamingToolCall {
  id: string;
  hasUpstreamId?: boolean;
  toolName?: string;
  title: string;
  status: AcpToolStatus;
  args?: string;
  output?: string;
  outputTruncated?: boolean;
}

export type StreamingBlock =
  | {
      kind: "thinking";
      id: string;
      text: string;
    }
  | {
      kind: "assistantText";
      id: string;
      text: string;
    }
  | {
      kind: "toolGroup";
      id: string;
      calls: StreamingToolCall[];
    };

export interface ServerStreamingTurn {
  sessionId: string;
  userPrompt: string;
  attachments?: PromptAttachment[];
  assistantText: string;
  thoughtText: string;
  activity?: string;
  blocks?: StreamingBlock[];
  startedAt: number;
}

export interface SkillInfo {
  name: string;
  description: string;
  source: string;
  path: string;
  workspacePath: string;
  modelBinding?: ExtensionModelBinding;
}

export type AccessUrlKind = "tunnel" | "tailscale" | "lan" | "bonjour" | "local";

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

export type DiffFileGroup = "unstaged" | "staged" | "untracked";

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
  /** Working-tree section group; omitted by older endpoints defaults to unstaged. */
  group?: DiffFileGroup;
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
        attachments?: PromptAttachment[];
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
        attachments?: PromptAttachment[];
      };
    }
  | {
      kind: "update";
      data: {
        sessionId: string;
        kind: AcpUpdateKind;
        text: string;
        tool?: AcpToolUpdate;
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
        agentType?: AgentType | null;
        sessionId: string | null;
        models: AgentModelInfo[];
        currentModelId: string | null;
      };
    }
  | {
      kind: "contextUsageUpdated";
      data: {
        sessionId: string;
        usage: SessionContextUsage;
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
      modelsCatalog?: AgentModelCatalog;
      codingAgentSettings?: CodingAgentSettings;
      agentDiscoveryStatuses?: AgentDiscoveryStatus[];
      codingAgentQuotas?: Record<string, CodingAgentQuota>;
      sessionErrors: Record<string, string>;
      keepAwake?: boolean;
      remoteIntercept: boolean;
      autoApprove: AutoApproveConfig;
      unreadNotificationsCount: number;
      notificationPreferences: NotificationPreferences;
    }
  | {
      type: "notificationCreated";
      notification: NotificationRecord;
      unreadCount: number;
    }
  | {
      type: "notificationsChanged";
      unreadCount: number;
    }
  | {
      type: "notificationPreferencesUpdated";
      preferences: NotificationPreferences;
    }
  | {
      type: "modelsCatalogUpdated";
      modelsCatalog: AgentModelCatalog;
      agentDiscoveryStatuses?: AgentDiscoveryStatus[];
      availableModels: AgentModelInfo[];
      defaultModelId: string | null;
    }
  | {
      type: "codingAgentSettingsUpdated";
      codingAgentSettings: CodingAgentSettings;
      defaultModelId: string | null;
    }
  | {
      type: "codingAgentQuotasUpdated";
      codingAgentQuotas: Record<string, CodingAgentQuota>;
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
      type: "accessUrlsUpdated";
      accessUrls: AccessEndpoint[];
    }
  | {
      type: "projectCloneJobsUpdated";
      projectCloneJobs: ProjectCloneJob[];
    }
  | {
      type: "gitForgeUpdated";
    }
  | {
      type: "extensionsUpdated";
      skillsChanged: boolean;
    }
  | {
      type: "resync";
    };

export interface HealthResponse {
  ok: boolean;
  app: AppInfo;
  nodeName?: string;
  authRequired: boolean;
}

export interface StateResponse {
  app: AppInfo;
  nodeName?: string;
  sessions: Session[];
  projects: Project[];
  labels: SessionLabel[];
  groups: SessionGroup[];
  pendingPermissions: PendingPermissionInfo[];
  streamingTurns: ServerStreamingTurn[];
  availableModels: AgentModelInfo[];
  defaultModelId: string | null;
  modelsCatalog?: AgentModelCatalog;
  codingAgentSettings?: CodingAgentSettings;
  agentDiscoveryStatuses?: AgentDiscoveryStatus[];
  codingAgentQuotas?: Record<string, CodingAgentQuota>;
  sessionErrors: Record<string, string>;
  warnings: string[];
  keepAwake: boolean;
  remoteIntercept: boolean;
  autoApprove: AutoApproveConfig;
  pushSupported: boolean;
  accessUrls: AccessEndpoint[];
  workflowTemplates: WorkflowTemplate[];
  workflowRuns: WorkflowRun[];
  features?: FeatureView[];
  automationJobs?: AutomationJob[];
  automationRuns?: AutomationRun[];
  defaultWorkspaceDir?: string;
  projectCloneJobs?: ProjectCloneJob[];
  editors?: EditorsSnapshot;
  hiddenProjects?: string[];
  openPrCount?: number;
  gitAccounts?: GitAccountPublic[];
  watchedRepos?: WatchedRepo[];
  extensions?: ExtensionsSummary;
  unreadNotificationsCount: number;
  notificationPreferences: NotificationPreferences;
}

export type GitProvider = "github" | "gitlab";

export interface GitAccountPublic {
  id: string;
  provider: GitProvider;
  label: string;
  baseUrl: string;
  webUrl: string;
  username: string;
  avatarUrl?: string;
  lastError?: string;
  createdAt: number;
}

export interface WatchedRepo {
  id: string;
  accountId: string;
  provider: GitProvider;
  fullName: string;
  defaultBranch?: string;
  webUrl?: string;
  notifyNewPr: boolean;
  openPrCount?: number;
  createdAt: number;
}

export interface RemoteRepoCandidate {
  fullName: string;
  defaultBranch?: string;
  webUrl?: string;
  private: boolean;
  alreadyWatched: boolean;
  localProjectName?: string;
}

export interface GitNamespace {
  id: string;
  name: string;
  fullPath: string;
  kind: string;
}

export interface CreateRemoteRepoInput {
  name: string;
  description?: string;
  private?: boolean;
  namespace?: string;
  autoInit?: boolean;
  watch?: boolean;
}

export interface CreatedRemoteRepo {
  fullName: string;
  defaultBranch?: string;
  webUrl?: string;
  cloneUrl?: string;
  private: boolean;
  watchedRepo?: WatchedRepo;
}

export interface PullRequestStage {
  stage: string;
  status: string;
  rawStatus?: string;
}

export interface PullRequestSummary {
  id: string;
  watchedRepoId: string;
  accountId: string;
  provider: GitProvider;
  repoFullName: string;
  number: number;
  title: string;
  state: string;
  draft: boolean;
  author: string;
  authorAvatar?: string;
  sourceBranch: string;
  targetBranch: string;
  headSha?: string;
  mergeCommitSha?: string;
  ciStatus?: string;
  pipelineStatus?: string;
  pipelineStages?: PullRequestStage[];
  mergeable?: string;
  webUrl: string;
  createdAt: number;
  updatedAt: number;
  mergedAt?: number | null;
  cherryPickOfNumber?: number;
  cherryPicks?: PullRequestSummary[];
  isContextParent?: boolean;
}

export interface PullRequestCommit {
  sha: string;
  shortSha: string;
  message: string;
  authorName: string;
  authorUsername?: string;
  createdAt: number;
}

export interface PullRequestComment {
  id: string;
  author: string;
  authorAvatar?: string;
  body: string;
  kind: string;
  createdAt: number;
}

export interface PullRequestCheck {
  name: string;
  stage?: string;
  status: string;
  rawStatus?: string;
  webUrl?: string;
}

export interface PullRequestDetail extends PullRequestSummary {
  body: string;
  approvedCount: number;
  approvedByMe: boolean;
  commentsCount: number;
  commits: PullRequestCommit[];
  comments: PullRequestComment[];
  checks: PullRequestCheck[];
  files: DiffFileSummary[];
  diffTruncated: boolean;
  totalFiles: number;
  totalAdditions: number;
  totalDeletions: number;
  allowedMergeMethods: string[];
  canDeleteSourceBranch: boolean;
  parentPr?: PullRequestSummary | null;
  siblingCherryPicks?: PullRequestSummary[];
}

export interface PRReviewInput {
  action: "approve" | "request_changes" | "comment";
  body?: string;
}

export interface PRMergeInput {
  method?: string;
  deleteBranch?: boolean;
  commitMessage?: string;
  headSha?: string;
}

export interface PRMergeResult {
  merged: boolean;
  sha?: string;
  message?: string;
  deletedBranch?: boolean;
  warning?: string;
}

export interface RepoBranch {
  name: string;
  default: boolean;
  protected: boolean;
}

export interface PRCherryPickInput {
  targetBranch: string;
  createMergeRequest: boolean;
  message?: string;
}

export interface PRCherryPickResult {
  cherryPicked: boolean;
  targetBranch: string;
  branchName?: string;
  commitSha?: string;
  commitWebUrl?: string;
  mergeRequestNumber?: number;
  mergeRequestWebUrl?: string;
  message?: string;
}

// --- Project Git panel (core gitops) ---

export interface GitAheadBehind {
  ahead: number;
  behind: number;
}

export interface GitRepoStatus {
  repoRoot: string;
  branch: string | null;
  detachedHead: boolean;
  headOid: string;
  upstream: string | null;
  aheadBehind: GitAheadBehind;
  isDirty: boolean;
  stagedCount: number;
  unstagedCount: number;
  untrackedCount: number;
  conflictedCount: number;
  isProtectedBranch: boolean;
}

export type CommitRefKind =
  | "head"
  | "localBranch"
  | "remoteBranch"
  | "tag"
  | "stash"
  | "other";

export interface CommitRefBadge {
  kind: CommitRefKind;
  label: string;
  isCurrent: boolean;
}

export interface CommitGraphEntry {
  sha: string;
  shortSha: string;
  parents: string[];
  subject: string;
  author: string;
  authorEmail: string;
  timestamp: number;
  date: string;
  refs: CommitRefBadge[];
}

export interface GraphEdge {
  fromLane: number;
  toLane: number;
  colorIndex: number;
  isMerge: boolean;
  isPassThrough: boolean;
}

export interface CommitGraphRow {
  entry: CommitGraphEntry;
  lane: number;
  colorIndex: number;
  activeLanes: number;
  edges: GraphEdge[];
}

export interface CommitDiff {
  sha: string;
  shortSha: string;
  parents: string[];
  baseRef: string;
  isMerge: boolean;
  isRoot: boolean;
  subject: string;
  body: string;
  author: string;
  authorEmail: string;
  timestamp: number;
  date: string;
  refs: CommitRefBadge[];
  totalFiles: number;
  totalAdditions: number;
  totalDeletions: number;
  truncated: boolean;
  files: DiffFileSummary[];
  diff: string;
}

/** Alias matching the Rust `CommitDiffDetail` response type. */
export type CommitDiffDetail = CommitDiff;

export interface BranchInfo {
  name: string;
  isCurrent: boolean;
  isRemote: boolean;
  upstream: string | null;
  aheadBehind: GitAheadBehind;
  lastCommitOid: string;
  lastCommitSubject: string;
  isProtected: boolean;
}

export interface DirtyWorkingTree {
  currentBranch: string | null;
  targetBranch: string;
  stagedCount: number;
  unstagedCount: number;
  untrackedCount: number;
  conflictedCount: number;
}

export interface SwitchGitBranchSwitched {
  status: "switched";
  branch: string;
  previousBranch: string | null;
}

export interface SwitchGitBranchDirty {
  status: "dirtyTree";
  error: string;
  code: "dirty_working_tree";
  dirty: DirtyWorkingTree;
}

export type SwitchGitBranchResult =
  | SwitchGitBranchSwitched
  | SwitchGitBranchDirty;

export interface StashEntry {
  index: number;
  reference: string;
  branch: string | null;
  message: string;
  oid: string;
  timestamp: number;
  date: string;
}

export interface CommitOutcome {
  commitHash: string;
  shortHash: string;
  branch: string | null;
  isProtectedBranch: boolean;
  message: string;
}

export interface AmendOutcome extends CommitOutcome {
  previousHeadOid: string;
  previousHeadPushed: boolean;
  wasPushed: boolean;
}

export interface FetchOutcome {
  branch: string | null;
  upstream: string | null;
  aheadBehind: GitAheadBehind;
  updated: boolean;
  isProtectedBranch: boolean;
}

export interface PullOutcome {
  branch: string;
  upstream: string;
  headOid: string;
  updated: boolean;
  isProtectedBranch: boolean;
}

export interface PushOutcome {
  branch: string;
  remote: string;
  upstreamRef: string;
  headOid: string;
  isProtectedBranch: boolean;
}

export interface CommitAndPushOutcome {
  commit: CommitOutcome;
  push: PushOutcome;
}

export interface GitStageRequest {
  path?: string;
  all?: boolean;
}

export interface GitCreateBranchInput {
  name: string;
  startPoint?: string;
}

export interface GitRenameBranchInput {
  oldName: string;
  newName: string;
}

export interface GitDeleteBranchInput {
  name: string;
  force?: boolean;
}

export interface GitDeleteBranchResult {
  ok: boolean;
  deleted: string;
}

export interface GitPushStashInput {
  message?: string;
  includeUntracked?: boolean;
}

export interface GitPushStashResult {
  saved: boolean;
  stash: StashEntry | null;
}

export interface GitGraphQuery {
  limit?: number;
  skip?: number;
  ref?: string;
  search?: string;
}

export type WorkflowStepKind =
  | "agent_prompt"
  | "checkpoint"
  | "update_task_status";

export type WorkflowSessionMode = "continue" | "new" | "new_sub" | "existing";

export type WorkflowRetrySessionMode = "reuse" | "new";

export type WorkflowStepStatus =
  | "pending"
  | "running"
  | "waiting"
  | "completed"
  | "failed"
  | "skipped";

export type WorkflowRunStatus =
  | "running"
  | "waiting_checkpoint"
  | "paused"
  | "completed"
  | "failed"
  | "cancelled";

export interface WorkflowStepSpec {
  id?: string;
  title?: string;
  kind: WorkflowStepKind;
  prompt?: string;
  attachments?: PromptAttachment[];
  sessionMode?: WorkflowSessionMode;
  targetSessionId?: string;
  subagentId?: string;
  agentType?: AgentType | null;
  model?: string;
  hiddenContext?: string;
  targetStatus?: string;
}

export interface WorkflowTemplate {
  id: string;
  name: string;
  description?: string;
  defaultProjectName?: string;
  defaultAgent?: AgentType | null;
  autoApprove: boolean;
  steps: WorkflowStepSpec[];
  createdAt: number;
  updatedAt: number;
}

export interface WorkflowStepRun extends WorkflowStepSpec {
  id: string;
  status: WorkflowStepStatus;
  renderedPrompt?: string;
  sessionId?: string;
  outputSummary?: string;
  note?: string;
  pendingRetryNote?: string;
  pendingRetryMode?: WorkflowRetrySessionMode;
  errorMessage?: string;
  attempts: number;
  startedAt?: number | null;
  finishedAt?: number | null;
}

export interface WorkflowRun {
  id: string;
  templateId?: string;
  templateName?: string;
  name: string;
  nodeId: string;
  projectName: string;
  workspacePath: string;
  taskId?: string;
  attachedSessionId?: string;
  parentSessionId?: string;
  groupId?: string;
  sessionTitle?: string;
  defaultAgent: AgentType;
  autoApprove: boolean;
  inputTitle?: string;
  inputDescription?: string;
  initialOutput?: string;
  status: WorkflowRunStatus;
  currentStepIndex: number;
  waitingCurrentTurn: boolean;
  waitingTargetSessionId?: string;
  currentSessionId?: string;
  sessionIds?: string[];
  pauseReason?: string;
  errorMessage?: string;
  steps: WorkflowStepRun[];
  createdAt: number;
  updatedAt: number;
  finishedAt?: number | null;
}

export interface WorkflowTemplateInput {
  name: string;
  description?: string;
  defaultProjectName?: string;
  defaultAgent?: AgentType | null;
  autoApprove?: boolean;
  steps: WorkflowStepSpec[];
}

export interface StartWorkflowRunInput {
  name?: string;
  templateId?: string;
  nodeId?: string;
  workspacePath: string;
  projectName?: string;
  taskId?: string;
  attachSessionId?: string;
  parentSessionId?: string;
  groupId?: string;
  sessionTitle?: string;
  defaultAgent?: AgentType | null;
  autoApprove?: boolean;
  inputTitle?: string;
  inputDescription?: string;
  steps?: WorkflowStepSpec[];
}

export type ResumeWorkflowRunAction = "retry" | "skip";

export interface ResumeWorkflowRunInput {
  action?: ResumeWorkflowRunAction;
  retrySessionMode?: WorkflowRetrySessionMode;
  note?: string;
}

export type CheckpointDecisionAction = "continue" | "retry" | "cancel";

export interface CheckpointDecisionInput {
  action: CheckpointDecisionAction;
  targetStepIndex?: number;
  retrySessionMode?: WorkflowRetrySessionMode;
  note?: string;
}

export interface CancelWorkflowRunInput {
  stopActiveSession?: boolean;
}

export interface UpdateWorkflowRunProjectInput {
  workspacePath: string;
  projectName?: string;
  nodeId?: string;
}

export type FeatureAdvanceMode = "auto" | "confirm";

export type FeatureTaskStatus =
  | "draft"
  | "todo"
  | "reopen"
  | "doing"
  | "review"
  | "done"
  | "failed";

export type FeatureStatus =
  | "planning"
  | "plan_failed"
  | "draft"
  | "waiting_confirm"
  | "running"
  | "paused"
  | "done"
  | "ready";

export interface FeatureTask {
  id: string;
  title: string;
  description?: string;
  acceptanceCriteria?: string[];
  status: FeatureTaskStatus;
  order: number;
  agentType?: AgentType | null;
  model?: string;
  sessionIds?: string[];
  latestSessionId?: string;
  outputSummary?: string;
  lastError?: string;
  createdAt: number;
  updatedAt: number;
  startedAt?: number | null;
  finishedAt?: number | null;
}

export interface FeatureProgress {
  status: FeatureStatus;
  totalTasks: number;
  doneTasks: number;
  doingTasks: number;
  reviewTasks: number;
  failedTasks: number;
  percent: number;
  currentTaskId?: string | null;
  currentTaskTitle?: string | null;
  activeRunStatus?: WorkflowRunStatus | null;
}

/** Flat wire format matching Rust `FeatureView` (`#[serde(flatten)] feature` + `progress`). */
export interface FeatureView {
  id: string;
  projectName: string;
  workspacePath: string;
  title: string;
  requirement: string;
  confirmed: boolean;
  advanceMode: FeatureAdvanceMode;
  defaultAgent: AgentType;
  defaultModel?: string;
  autoApprove: boolean;
  planningRunId?: string;
  planningSessionId?: string;
  planError?: string;
  activeRunId?: string;
  groupId?: string;
  tasks: FeatureTask[];
  createdAt: number;
  updatedAt: number;
  finishedAt?: number | null;
  progress: FeatureProgress;
}

export interface FeaturesResponse {
  features: FeatureView[];
}

export interface CreateFeatureInput {
  workspacePath: string;
  projectName?: string;
  title?: string;
  requirement: string;
  defaultAgent?: AgentType;
  defaultModel?: string;
  advanceMode?: FeatureAdvanceMode;
  autoApprove?: boolean;
  autoPlan?: boolean;
  templateId?: string;
  executionPolicy?: {
    autonomyLevel?: "conservative" | "bounded" | "high";
    failurePolicy?: "continue_independent" | "fail_fast";
    maxConcurrency?: number;
    maxRetriesPerStep?: number;
    maxFixSteps?: number;
    fallbackAgents?: AgentType[];
    allowAutoResolveMinorConflicts?: boolean;
    evaluateCommands?: string[];
    enableAiReview?: boolean;
  };
}

export interface UpdateFeatureInput {
  title?: string;
  requirement?: string;
  advanceMode?: FeatureAdvanceMode;
  defaultAgent?: AgentType;
  defaultModel?: string;
  autoApprove?: boolean;
}

export interface CreateTaskInput {
  title: string;
  description?: string;
  acceptanceCriteria?: string[];
  agentType?: AgentType;
  model?: string;
}

export interface UpdateTaskInput {
  title?: string;
  description?: string;
  acceptanceCriteria?: string[];
  /** Pass `null` to clear the task agent override; omit to leave unchanged. */
  agentType?: AgentType | null;
  model?: string;
  status?: FeatureTaskStatus;
}

export interface RunFeatureInput {
  advanceMode?: FeatureAdvanceMode;
  startFromTaskId?: string;
}

export interface RunTaskInput {
  advanceMode?: FeatureAdvanceMode;
}

export type AutomationTriggerKind = "schedule";

export type AutomationScheduleKind =
  | "once"
  | "daily"
  | "weekly"
  | "monthly"
  | "interval";

export type AutomationActionKind = "session" | "workflow";

export type AutomationSessionMode = "new" | "existing";

export type AutomationRunStatus =
  | "dispatching"
  | "triggered"
  | "skipped"
  | "failed";

export type AutomationTriggerSource = "schedule" | "manual";

export const MAX_AUTOMATION_NAME_CHARS = 120;
export const MAX_AUTOMATION_INTERVAL_MINUTES = 43200;
export const MAX_AUTOMATION_RUN_ATS = 20;
export const MAX_AUTOMATION_SKIP_DATES = 365;
export const MAX_AUTOMATION_SKIP_DATE_RANGE_DAYS = 90;
export const MAX_AUTOMATION_TIMES_OF_DAY = 24;
export const MAX_AUTOMATION_FOLLOW_UP_TEMPLATES = 5;
export const MAX_AUTOMATION_FOLLOW_UP_STEPS = 10;

export interface AutomationSchedule {
  kind: AutomationScheduleKind;
  runAt?: number;
  runAts?: number[];
  timeOfDay?: string;
  timesOfDay?: string[];
  weekdays?: number[];
  daysOfMonth?: number[];
  intervalMinutes?: number;
  skipWeekdays?: number[];
  skipDates?: string[];
}

export interface AutomationAction {
  kind: AutomationActionKind;
  workspacePath?: string;
  projectName?: string;
  nodeId?: string;
  agentType?: AgentType | null;
  sessionMode?: AutomationSessionMode;
  sessionId?: string;
  prompt?: string;
  templateId?: string;
  templateName?: string;
  inputTitle?: string;
  inputDescription?: string;
  groupId?: string;
  groupName?: string;
  followUpTemplateIds?: string[];
  followUpTemplateNames?: string[];
  followUpSteps?: WorkflowStepSpec[];
}

export interface AutomationJob {
  id: string;
  name: string;
  enabled: boolean;
  autoApprove: boolean;
  titleTimestamp?: boolean;
  triggerKind: AutomationTriggerKind;
  schedule: AutomationSchedule;
  action: AutomationAction;
  nextRunAt?: number;
  lastRunAt?: number;
  lastRunId?: string;
  lastRunStatus?: AutomationRunStatus;
  lastRunMessage?: string;
  lastSessionId?: string;
  lastWorkflowRunId?: string;
  createdAt: number;
  updatedAt: number;
  importedFromHub?: boolean;
}

export interface AutomationRun {
  id: string;
  jobId: string;
  jobName: string;
  triggerSource: AutomationTriggerSource;
  scheduledFor?: number;
  status: AutomationRunStatus;
  skipReason?: string;
  message?: string;
  actionKind: AutomationActionKind;
  projectName?: string;
  sessionId?: string;
  workflowRunId?: string;
  startedAt: number;
  finishedAt?: number;
}

export interface AutomationJobInput {
  name: string;
  enabled: boolean;
  autoApprove?: boolean;
  titleTimestamp?: boolean;
  triggerKind?: AutomationTriggerKind;
  schedule: AutomationSchedule;
  action: AutomationAction;
}

export interface AutomationJobPatch {
  name?: string;
  enabled?: boolean;
  autoApprove?: boolean;
  titleTimestamp?: boolean;
  schedule?: AutomationSchedule;
  action?: AutomationAction;
}

export interface AutomationsResponse {
  jobs: AutomationJob[];
}

export interface AutomationRunsResponse {
  runs: AutomationRun[];
}

export interface AutomationJobDetailResponse {
  job: AutomationJob;
  runs: AutomationRun[];
}

export interface WorkflowTemplatesResponse {
  templates: WorkflowTemplate[];
}

export interface WorkflowRunsResponse {
  runs: WorkflowRun[];
}

export interface LabelsResponse {
  labels: SessionLabel[];
}

export interface GroupsResponse {
  groups: SessionGroup[];
}

export interface SetGroupSessionsResponse {
  group: SessionGroup;
}

export interface DeleteSessionResponse {
  ok: boolean;
  deletedSessionId: string;
}

export interface SkillsResponse {
  skills: SkillInfo[];
}

export type ReplySuggestionKind =
  | "option"
  | "alternative"
  | "proceed"
  | "confirm";

export type ReplyLanguage = "vi" | "en";

export type ReplySuggestionCategory =
  | "listed_options"
  | "inline_choice"
  | "proceed"
  | "yes_no";

export interface ReplySuggestion {
  id: string;
  label: string;
  text: string;
  kind: ReplySuggestionKind;
}

export interface ReplySuggestionResult {
  language: ReplyLanguage;
  category: ReplySuggestionCategory;
  suggestions: ReplySuggestion[];
}

export interface MessagesResponse {
  session: Session;
  messages: ChatMessage[];
  hasMore: boolean;
  nextBeforeStep: number | null;
  replySuggestions?: ReplySuggestionResult | null;
}

export interface SubagentMessagesResponse {
  parentSession: Session;
  subagent: SubagentInfo;
  messages: ChatMessage[];
  hasMore: boolean;
  nextBeforeStep: number | null;
}

export interface StopSubagentResponse {
  ok: boolean;
  subagentId: string;
  lsCancelled: boolean;
  warning?: string;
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

// --- Notification Center (Tier-1 preferences + stored records) ---

export type NotificationCategory = "session" | "git" | "workflow" | "update";

export type NotificationKind =
  | "session_done"
  | "session_error"
  | "session_permission"
  | "git_new_pr"
  | "workflow_checkpoint"
  | "workflow_status"
  | "automation_status"
  | "app_update";

export type NotificationSeverity = "info" | "success" | "warning" | "error";

export type NotificationTarget =
  | {
      type: "session";
      sessionId: string;
      subagentId?: string;
    }
  | {
      type: "pull_request";
      repoId: string;
      number: number;
    }
  | {
      type: "workflow_run";
      runId: string;
      featureId?: string;
      sessionId?: string;
    }
  | {
      type: "automation_job";
      jobId: string;
      runId?: string;
      sessionId?: string;
    }
  | {
      type: "app_update";
      version: string;
    };

export interface NotificationRecord {
  id: string;
  category: NotificationCategory;
  kind: NotificationKind;
  severity: NotificationSeverity;
  title: string;
  subtitle?: string;
  body: string;
  projectName?: string;
  target?: NotificationTarget;
  dedupeKey?: string;
  createdAtMs: number;
  readAtMs?: number;
}

export interface NotificationPreferences {
  enabled: boolean;
  sessionDone: boolean;
  sessionError: boolean;
  sessionPermission: boolean;
  gitNewPr: boolean;
  workflowCheckpoint: boolean;
  workflowStatus: boolean;
  automationStatus: boolean;
  appUpdate: boolean;
}

export type NotificationPreferencesPatch = Partial<NotificationPreferences>;

export interface NotificationsListResponse {
  notifications: NotificationRecord[];
  unreadCount: number;
}

export interface NotificationPreferencesResponse {
  preferences: NotificationPreferences;
}

export interface MarkNotificationReadResponse {
  ok: boolean;
  notification?: NotificationRecord;
  unreadCount: number;
}

export interface MarkAllNotificationsReadResponse {
  updated: number;
  unreadCount: number;
}

export interface DeleteNotificationResponse {
  ok: boolean;
  unreadCount: number;
}

export interface ClearNotificationsResponse {
  deleted: number;
  unreadCount: number;
}

export type WsConnectionStatus =
  | "connecting"
  | "connected"
  | "reconnecting"
  | "disconnected";

// --- Stage 5C: Extensions (Custom Subagents, Skills & Model Bindings, MCP Servers) ---

export type ExtensionScope = "global" | "project";

export type ExtensionsTab = "subagents" | "skills" | "mcp";

export type ExtensionSyncState =
  | "synced"
  | "disabled"
  | "unsupported"
  | "conflict"
  | "error"
  | "auto_loaded";

export type ExtensionModelMode = "inherit" | "per_agent" | "pinned";

export type ExtensionSkillOrigin = "custom" | "external" | "plugin" | "builtin";

export type MCPTransport = "stdio" | "http";

export interface ExtensionSyncTargets {
  antigravity: boolean;
  opencode: boolean;
  codex: boolean;
}

export interface ExtensionCLISyncEntry {
  state: ExtensionSyncState;
  path?: string;
  message?: string;
}

export interface ExtensionSyncStatus {
  antigravity: ExtensionCLISyncEntry;
  opencode: ExtensionCLISyncEntry;
  codex: ExtensionCLISyncEntry;
  updatedAt?: number;
}

export interface ExtensionModelBinding {
  mode: ExtensionModelMode;
  pinnedAgent?: AgentType;
  pinnedModel?: string;
  modelsByAgent?: Record<string, string>;
  antigravitySubagentTier?: string;
}

export interface CustomSubagent {
  id: string;
  handle: string;
  name: string;
  description?: string;
  instructions: string;
  permissionMode: string;
  skillNames?: string[];
  modelBinding: ExtensionModelBinding;
  scope: ExtensionScope;
  projectId?: string;
  workspacePath?: string;
  syncTargets: ExtensionSyncTargets;
  syncStatus: ExtensionSyncStatus;
  createdAt: number;
  updatedAt: number;
}

export interface ManagedSkillOverlay {
  overlayKey: string;
  scope: ExtensionScope;
  projectId?: string;
  workspacePath?: string;
  slug: string;
  modelBinding: ExtensionModelBinding;
  syncTargets: ExtensionSyncTargets;
  managed?: boolean;
  updatedAt: number;
}

export interface ExtensionSkillRecord {
  overlayKey: string;
  slug: string;
  name: string;
  description: string;
  scope: ExtensionScope;
  projectId?: string;
  workspacePath?: string;
  path?: string;
  source?: string;
  origin: ExtensionSkillOrigin;
  editable: boolean;
  hasSupportingFiles?: boolean;
  modelBinding: ExtensionModelBinding;
  syncTargets: ExtensionSyncTargets;
  syncStatus: ExtensionSyncStatus;
  updatedAt?: number;
}

export interface SecretKVEntry {
  key: string;
  value: string;
  isSecret: boolean;
  hasValue: boolean;
}

export interface SecretKVInput {
  key: string;
  value: string;
  isSecret: boolean;
  preserveExisting?: boolean;
}

export interface MCPTestSummary {
  ok: boolean;
  durationMs: number;
  toolCount: number;
  serverName?: string;
  serverVersion?: string;
  error?: string;
  testedAt: number;
}

export interface MCPToolInfo {
  name: string;
  description?: string;
  parameters?: string[];
  summary?: string;
}

export interface MCPTestResult {
  ok: boolean;
  durationMs: number;
  protocolVersion?: string;
  serverName?: string;
  serverVersion?: string;
  tools?: MCPToolInfo[];
  error?: string;
  stderr?: string;
  testedAt: number;
}

export interface MCPServerPublic {
  id: string;
  name: string;
  description?: string;
  transport: MCPTransport;
  command?: string;
  args?: string[];
  envEntries?: SecretKVEntry[];
  url?: string;
  headerEntries?: SecretKVEntry[];
  scope: ExtensionScope;
  projectId?: string;
  workspacePath?: string;
  syncTargets: ExtensionSyncTargets;
  syncStatus: ExtensionSyncStatus;
  lastTest?: MCPTestSummary;
  createdAt: number;
  updatedAt: number;
}

export interface ExternalSubagentItem {
  id: string;
  sourceCli: AgentType;
  sourcePath: string;
  scope: ExtensionScope;
  projectId?: string;
  workspacePath?: string;
  handle: string;
  name?: string;
  description?: string;
  instructions?: string;
  permissionMode?: string;
  model?: string;
  skillNames?: string[];
}

export interface ExternalMCPItem {
  id: string;
  sourceCli: AgentType;
  sourcePath: string;
  scope: ExtensionScope;
  projectId?: string;
  workspacePath?: string;
  name: string;
  transport: MCPTransport;
  command?: string;
  args?: string[];
  envEntries?: SecretKVEntry[];
  url?: string;
  headerEntries?: SecretKVEntry[];
}

export interface ExtensionsSnapshot {
  subagents: CustomSubagent[];
  skills: ExtensionSkillRecord[];
  mcpServers: MCPServerPublic[];
  externalSubagents: ExternalSubagentItem[];
  externalMcpServers: ExternalMCPItem[];
}

export interface ExtensionsSummary {
  subagents: CustomSubagent[];
  skillOverlays: ManagedSkillOverlay[];
  mcpCount: number;
  externalCount: number;
}

export interface SkillContentResult {
  path: string;
  description: string;
  body: string;
  raw: string;
}

export interface MCPImportJSONResult {
  preview: MCPServerPublic[];
  created?: MCPServerPublic[];
  mcpServers?: MCPServerPublic[];
}

export interface SubagentInput {
  handle: string;
  name: string;
  description?: string;
  instructions: string;
  permissionMode?: string;
  skillNames?: string[];
  modelBinding: ExtensionModelBinding;
  scope: ExtensionScope;
  projectId?: string;
  workspacePath?: string;
  syncTargets?: ExtensionSyncTargets;
  forceAdopt?: boolean;
}

export interface MCPServerInput {
  name: string;
  description?: string;
  transport: MCPTransport;
  command?: string;
  args?: string[];
  envEntries?: SecretKVInput[];
  url?: string;
  headerEntries?: SecretKVInput[];
  scope: ExtensionScope;
  projectId?: string;
  workspacePath?: string;
  syncTargets?: ExtensionSyncTargets;
  forceAdopt?: boolean;
  forceAdoptCli?: AgentType;
}

export type SessionFileScope = "workspace" | "artifact";
export type SessionFileKind = "markdown" | "code";

export interface SessionMarkdownFile {
  path: string;
  displayPath: string;
  agentPath: string;
  name: string;
  scope: SessionFileScope;
  kind: SessionFileKind;
  language: string;
  readOnly: boolean;
  exists: boolean;
  sizeBytes: number;
  updatedAt?: string;
  touchedByTool: boolean;
  mentionedInChat: boolean;
}

export interface SessionMarkdownListResponse {
  sessionId: string;
  files: SessionMarkdownFile[];
}

export interface SessionMarkdownContentResponse {
  sessionId: string;
  path: string;
  displayPath: string;
  agentPath: string;
  name: string;
  scope: SessionFileScope;
  kind: SessionFileKind;
  language: string;
  readOnly: boolean;
  content: string;
  hash: string;
  sizeBytes: number;
  updatedAt?: string;
  exists: boolean;
}

export interface SaveSessionMarkdownRequest {
  path: string;
  content: string;
  expectedHash: string;
  force?: boolean;
}

export interface SaveSessionMarkdownResponse {
  ok: boolean;
  path: string;
  hash: string;
  sizeBytes: number;
  updatedAt?: string;
}

export type LineChangeKind =
  | "added"
  | "modified"
  | "deletedAbove"
  | "deletedBelow";

export interface FileLineChanges {
  status: DiffFileStatus | null;
  additions: number;
  deletions: number;
  lines: Record<string, LineChangeKind>;
  deletedMarkers: number[];
  truncated: boolean;
}
