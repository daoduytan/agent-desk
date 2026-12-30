import {
  MAX_FEATURE_TITLE_CHARS,
  MAX_GROUP_NAME_CHARS,
  MAX_TASK_TITLE_CHARS,
  type AcceptedResponse,
  type AgentType,
  type AmendOutcome,
  type BranchInfo,
  type CodingAgentsSettingsResponse,
  type CreateFeatureInput,
  type CreateTaskInput,
  type FeatureView,
  type FeaturesResponse,
  type FileLineChanges,
  type RefreshModelsResponse,
  type RunFeatureInput,
  type RunTaskInput,
  type UpdateFeatureInput,
  type UpdateTaskInput,
  type AskQuestionAnswer,
  type AutoApproveResponse,
  type AutoApproveScope,
  type AutomationJob,
  type AutomationJobDetailResponse,
  type AutomationJobInput,
  type AutomationJobPatch,
  type AutomationRun,
  type AutomationRunsResponse,
  type AutomationsResponse,
  type CancelWorkflowRunInput,
  type CheckpointDecisionInput,
  type CommitDiff,
  type CommitGraphRow,
  type CommitOutcome,
  type CustomSubagent,
  type DeleteSessionResponse,
  type DiffFileGroup,
  type DiffHunk,
  type DirListing,
  type EditorsSnapshot,
  type ExtensionModelBinding,
  type ExtensionScope,
  type ExtensionSkillRecord,
  type ExtensionSyncTargets,
  type ExtensionsSnapshot,
  type CreateRemoteRepoInput,
  type CreatedRemoteRepo,
  type FetchOutcome,
  type GitAccountPublic,
  type GitCreateBranchInput,
  type GitDeleteBranchInput,
  type GitDeleteBranchResult,
  type GitGraphQuery,
  type GitNamespace,
  type GitProvider,
  type GitPushStashInput,
  type GitPushStashResult,
  type GitRenameBranchInput,
  type GitRepoStatus,
  type GitStageRequest,
  type GroupsResponse,
  type HealthResponse,
  type KeepAwakeResponse,
  type LabelsResponse,
  type MCPImportJSONResult,
  type MCPServerInput,
  type MCPServerPublic,
  type MCPTestResult,
  type MCPTransport,
  type ManagedSkillOverlay,
  type MarkAllNotificationsReadResponse,
  type MarkNotificationReadResponse,
  type MessagesResponse,
  type ClearNotificationsResponse,
  type DeleteNotificationResponse,
  type NotificationCategory,
  type NotificationKind,
  type NotificationPreferencesPatch,
  type NotificationPreferencesResponse,
  type NotificationsListResponse,
  type OkResponse,
  type PRCherryPickInput,
  type PRCherryPickResult,
  type PRMergeInput,
  type PRMergeResult,
  type PRReviewInput,
  type Project,
  type ProjectCloneJob,
  type PromptAttachment,
  type PullOutcome,
  type PullRequestDetail,
  type PullRequestSummary,
  type PushOutcome,
  type PushSubscriptionPayload,
  type PushTestResponse,
  type RemoteInterceptResponse,
  type RemoteRepoCandidate,
  type RepoBranch,
  type ResumeWorkflowRunInput,
  type SaveSessionMarkdownRequest,
  type SaveSessionMarkdownResponse,
  type SecretKVInput,
  type Session,
  type SessionDiffSummary,
  type SessionFileDiff,
  type SessionFileKind,
  type SessionGroup,
  type SessionLabel,
  type SessionLifecycleState,
  type SessionMarkdownContentResponse,
  type SessionMarkdownListResponse,
  type SetGroupSessionsResponse,
  type SkillContentResult,
  type SkillsResponse,
  type StashEntry,
  type StartWorkflowRunInput,
  type StateResponse,
  type SwitchGitBranchResult,
  type StopSubagentResponse,
  type SubagentInput,
  type SubagentMessagesResponse,
  type UpdateWorkflowRunProjectInput,
  type VapidPublicKeyResponse,
  type WatchedRepo,
  type WorkflowRun,
  type WorkflowRunsResponse,
  type WorkflowStepSpec,
  type WorkflowTemplate,
  type WorkflowTemplateInput,
  type WorkflowTemplatesResponse,
  type WorkspaceFilesResponse,
  type WsConnectionStatus,
  type WsServerMessage,
} from "./types.ts";

export class ApiError extends Error {
  readonly status: number;
  readonly code?: string;

  constructor(status: number, message: string, code?: string) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.code = code;
  }
}

export class ApiRequestError extends ApiError {
  constructor(status: number, message: string, code?: string) {
    super(status, message, code);
    this.name = "ApiRequestError";
  }
}

const ERROR_CODE_MESSAGES: Record<string, string> = {
  invalid_session_id: "Invalid session ID.",
  invalid_title: "Invalid session title (max 200 characters).",
  invalid_lifecycle: "Invalid lifecycle status.",
  invalid_label_name: "Invalid label name (1–32 characters).",
  invalid_label_color: "Invalid label color.",
  duplicate_label: "Label name already exists (case-insensitive).",
  label_not_found: "Label not found (it may have been deleted).",
  too_many_labels: "Each session can have at most 10 labels.",
  unknown_label: "One or more labels do not exist or were deleted. Please try again.",
  invalid_project: "Invalid project or directory does not exist on disk.",
  session_not_found: "Session no longer exists or was deleted.",
  session_active: "Cannot perform this action while the session is running or awaiting approval.",
  session_has_queue:
    "Session still has queued messages — send or clear the queue first.",
  session_in_workflow:
    "Session is attached to an active workflow — complete or cancel the workflow first.",
  session_locked_by_workflow:
    "Workflow is currently running a step on this session — pause the workflow before sending a manual message.",
  workflow_template_not_found:
    "Workflow template not found (it may have been deleted).",
  workflow_run_not_found:
    "Workflow run not found (it may have been deleted).",
  workflow_run_active:
    "Cannot delete a running workflow — cancel it first.",
  workflow_run_not_active:
    "Workflow has already finished — cannot modify it.",
  invalid_transition:
    "Current workflow state does not allow this action.",
  invalid_workspace:
    "Invalid project directory (workspace) or it does not exist on disk.",
  empty_steps: "Workflow must have at least 1 step.",
  invalid_template_name: "Invalid template name (1–120 characters).",
  invalid_run_name: "Invalid workflow run name (max 120 characters).",
  invalid_step_title: "Step title must be at most 120 characters.",
  payload_too_large: "Request payload exceeds the 1 MiB limit.",
  invalid_group: `Invalid group name (1–${MAX_GROUP_NAME_CHARS} characters, no NUL characters).`,
  duplicate_group: "Group name already exists in this project.",
  group_not_found: "Group not found (it may have been deleted).",
  project_not_found: "Project not found.",
  session_project_mismatch: "Session does not belong to the same project as the selected group.",
  invalid_session_parent:
    "Cannot attach parent session (max depth of 1 and no self-reference allowed).",
  invalid_branch: "Invalid branch point.",
  empty_branch_snapshot:
    "No source messages at or before the selected step to branch from.",
  unsupported_agent: "Only Antigravity sessions can be created or branched.",
  subagent_not_found:
    "Subagent not found or does not belong to the selected session.",
  attachment_not_found: "Attachment not found (it may have been deleted).",
  attachment_bound:
    "Attachment is already attached to a message — cannot delete it.",
  attachment_forbidden: "You do not have access to this attachment.",
  attachment_too_large: "Attachment exceeds the allowed size limit.",
  unsupported_attachment_type:
    "Unsupported file type. Only PNG/JPEG/WebP/GIF images or UTF-8 text files are accepted.",
  invalid_attachment: "Invalid attachment.",
  project_path_exists: "This project directory is already registered.",
  project_active:
    "Cannot hide a project while it has active sessions, queues, or workflows.",
  outside_home: "Path is outside the user directory or allowed workspace area.",
  sensitive_path: "Access to sensitive system directories is not allowed.",
  clone_in_progress: "A clone is already in progress for this target directory.",
  invalid_project_name: "Invalid project directory name.",
  invalid_remote_url: "Invalid Git URL.",
  already_exists: "Target directory already exists on disk.",
  feature_not_found: "Feature not found (it may have been deleted).",
  invalid_feature_id: "Invalid Feature ID.",
  invalid_feature_title: `Invalid Feature title (max ${MAX_FEATURE_TITLE_CHARS} characters).`,
  invalid_requirement: "Feature requirement cannot be empty.",
  feature_already_confirmed: "Feature plan has already been confirmed.",
  feature_not_confirmed: "Confirm the Feature plan before performing this action.",
  feature_busy: "Feature is running or analyzing — wait or cancel first.",
  empty_tasks: "Feature has no tasks yet.",
  no_runnable_tasks: "No tasks are ready to run.",
  task_not_found: "Task not found (it may have been deleted).",
  task_running: "Task is running — pause or cancel it before editing.",
  task_in_review: "Task is awaiting review — approve or reopen it first.",
  invalid_task_title: `Invalid task title (max ${MAX_TASK_TITLE_CHARS} characters).`,
  invalid_task_status: "Invalid task status for this action.",
  invalid_task_order: "Invalid task order.",
  no_active_run: "Feature currently has no active run.",
  run_feature_mismatch: "Workflow run does not belong to this Feature.",
};

export function formatApiError(err: unknown, fallback: string): string {
  if (err instanceof ApiError) {
    if (err.code === "invalid_label") {
      return err.message.toLowerCase().includes("color")
        ? ERROR_CODE_MESSAGES.invalid_label_color
        : ERROR_CODE_MESSAGES.invalid_label_name;
    }
    if (err.code && err.code in ERROR_CODE_MESSAGES) {
      return ERROR_CODE_MESSAGES[err.code];
    }
    if (err.message.trim().length > 0) {
      return err.message;
    }
  }
  if (err instanceof Error && err.message.trim().length > 0) {
    return err.message;
  }
  return fallback;
}

async function requestJson<T>(path: string, init?: RequestInit): Promise<T> {
  const headers = new Headers(init?.headers);
  headers.set("ngrok-skip-browser-warning", "true");
  if (init?.body && !(init.body instanceof FormData) && !headers.has("Content-Type")) {
    headers.set("Content-Type", "application/json");
  }

  const res = await fetch(path, {
    ...init,
    credentials: "same-origin",
    headers,
  });

  if (!res.ok) {
    let message = `HTTP ${res.status}`;
    let code: string | undefined;
    try {
      const parsed = (await res.json()) as { error?: unknown; code?: unknown };
      if (typeof parsed.error === "string" && parsed.error.trim().length > 0) {
        message = parsed.error.trim();
      }
      if (typeof parsed.code === "string" && parsed.code.trim().length > 0) {
        code = parsed.code.trim();
      }
    } catch {
      // Ignore non-JSON error bodies.
    }
    throw new ApiRequestError(res.status, message, code);
  }

  return (await res.json()) as T;
}

export function getHealth(): Promise<HealthResponse> {
  return requestJson<HealthResponse>("/api/health");
}

export function verifyAuth(token: string): Promise<OkResponse> {
  return requestJson<OkResponse>("/api/auth/verify", {
    method: "POST",
    body: JSON.stringify({ token }),
  });
}

export function logoutAuth(): Promise<OkResponse> {
  return requestJson<OkResponse>("/api/auth/logout", {
    method: "POST",
  });
}

export function getState(presence?: {
  visible: boolean;
  endpoint?: string | null;
}): Promise<StateResponse> {
  const headers: Record<string, string> = {};
  const trimmedEndpoint = presence?.endpoint?.trim() ?? "";
  if (presence?.visible && trimmedEndpoint.length > 0) {
    headers["X-App-Visible"] = "1";
    headers["X-Push-Endpoint"] = trimmedEndpoint;
  }
  return requestJson<StateResponse>(
    "/api/state",
    Object.keys(headers).length > 0 ? { headers } : undefined
  );
}

export function getSkills(workspacePath?: string): Promise<SkillsResponse> {
  const params = new URLSearchParams();
  if (workspacePath && workspacePath.trim().length > 0) {
    params.set("workspacePath", workspacePath.trim());
  }
  const qs = params.toString();
  return requestJson<SkillsResponse>(qs ? `/api/skills?${qs}` : "/api/skills");
}

export function refreshModels(
  agentType?: string
): Promise<RefreshModelsResponse> {
  const clean = agentType?.trim();
  return requestJson<RefreshModelsResponse>("/api/models/refresh", {
    method: "POST",
    body: clean ? JSON.stringify({ agentType: clean }) : undefined,
  });
}

export function getCodingAgentSettings(): Promise<CodingAgentsSettingsResponse> {
  return requestJson<CodingAgentsSettingsResponse>(
    "/api/settings/coding-agents"
  );
}

export function updateCodingAgentSettings(patch: {
  defaultAgent?: string;
  agentEnabled?: { agentType: string; enabled: boolean };
  defaultModel?: { agentType: string; modelId: string | null };
}): Promise<CodingAgentsSettingsResponse> {
  return requestJson<CodingAgentsSettingsResponse>(
    "/api/settings/coding-agents",
    {
      method: "POST",
      body: JSON.stringify(patch),
    }
  );
}

export function refreshCodingAgentQuotas(
  agentType?: string
): Promise<import("./types").RefreshCodingAgentQuotasResponse> {
  const clean = agentType?.trim();
  return requestJson<import("./types").RefreshCodingAgentQuotasResponse>(
    "/api/settings/coding-agents/quota/refresh",
    {
      method: "POST",
      body: clean ? JSON.stringify({ agentType: clean }) : undefined,
    }
  );
}

export function createSession(params: {
  workspacePath?: string;
  prompt: string;
  model?: string;
  agentType?: string;
  parentSessionId?: string;
  groupId?: string;
  branchFromSessionId?: string;
  branchFromStepIndex?: number;
  attachments?: PromptAttachment[];
  hiddenContext?: string;
}): Promise<AcceptedResponse> {
  const payload: {
    workspacePath?: string;
    prompt: string;
    model?: string;
    agentType?: string;
    parentSessionId?: string;
    groupId?: string;
    branchFromSessionId?: string;
    branchFromStepIndex?: number;
    attachments?: PromptAttachment[];
    hiddenContext?: string;
  } = {
    prompt: params.prompt,
  };
  if (params.workspacePath && params.workspacePath.trim().length > 0) {
    payload.workspacePath = params.workspacePath.trim();
  }
  if (params.model && params.model.trim().length > 0) {
    payload.model = params.model.trim();
  }
  if (params.agentType && params.agentType.trim().length > 0) {
    payload.agentType = params.agentType.trim();
  }
  if (params.parentSessionId && params.parentSessionId.trim().length > 0) {
    payload.parentSessionId = params.parentSessionId.trim();
  }
  if (params.groupId && params.groupId.trim().length > 0) {
    payload.groupId = params.groupId.trim();
  }
  if (
    params.branchFromSessionId &&
    params.branchFromSessionId.trim().length > 0
  ) {
    payload.branchFromSessionId = params.branchFromSessionId.trim();
  }
  if (params.branchFromStepIndex !== undefined) {
    payload.branchFromStepIndex = params.branchFromStepIndex;
  }
  if (params.attachments && params.attachments.length > 0) {
    payload.attachments = params.attachments;
  }
  if (params.hiddenContext && params.hiddenContext.trim().length > 0) {
    payload.hiddenContext = params.hiddenContext.trim();
  }

  return requestJson<AcceptedResponse>("/api/sessions", {
    method: "POST",
    body: JSON.stringify(payload),
  });
}

export function getSessionMessages(
  sessionId: string,
  opts?: { limit?: number; beforeStep?: number }
): Promise<MessagesResponse> {
  const params = new URLSearchParams();
  if (opts?.limit !== undefined) {
    params.set("limit", String(opts.limit));
  }
  if (opts?.beforeStep !== undefined) {
    params.set("beforeStep", String(opts.beforeStep));
  }
  const qs = params.toString();
  const base = `/api/sessions/${encodeURIComponent(sessionId)}/messages`;
  return requestJson<MessagesResponse>(qs ? `${base}?${qs}` : base);
}

export function getSubagentMessages(
  parentId: string,
  subagentId: string,
  opts?: { limit?: number; beforeStep?: number }
): Promise<SubagentMessagesResponse> {
  const params = new URLSearchParams();
  if (opts?.limit !== undefined) {
    params.set("limit", String(opts.limit));
  }
  if (opts?.beforeStep !== undefined) {
    params.set("beforeStep", String(opts.beforeStep));
  }
  const qs = params.toString();
  const base = `/api/sessions/${encodeURIComponent(parentId)}/subagents/${encodeURIComponent(subagentId)}/messages`;
  return requestJson<SubagentMessagesResponse>(qs ? `${base}?${qs}` : base);
}

export function stopSubagent(
  parentId: string,
  subagentId: string
): Promise<StopSubagentResponse> {
  return requestJson<StopSubagentResponse>(
    `/api/sessions/${encodeURIComponent(parentId)}/subagents/${encodeURIComponent(subagentId)}/stop`,
    { method: "POST" }
  );
}

export function sendSessionPrompt(
  sessionId: string,
  params: {
    prompt: string;
    agentType?: AgentType;
    model?: string;
    attachments?: PromptAttachment[];
    hiddenContext?: string;
  }
): Promise<AcceptedResponse> {
  return requestJson<AcceptedResponse>(
    `/api/sessions/${encodeURIComponent(sessionId)}/prompt`,
    {
      method: "POST",
      body: JSON.stringify({
        prompt: params.prompt,
        agentType:
          params.agentType && params.agentType.trim().length > 0
            ? params.agentType.trim()
            : undefined,
        model: params.model && params.model.trim().length > 0 ? params.model.trim() : undefined,
        attachments:
          params.attachments && params.attachments.length > 0
            ? params.attachments
            : undefined,
        hiddenContext:
          params.hiddenContext && params.hiddenContext.trim().length > 0
            ? params.hiddenContext.trim()
            : undefined,
      }),
    }
  );
}

export function stopSession(sessionId: string): Promise<OkResponse> {
  return requestJson<OkResponse>(
    `/api/sessions/${encodeURIComponent(sessionId)}/stop`,
    { method: "POST" }
  );
}

export function fetchLabels(): Promise<LabelsResponse> {
  return requestJson<LabelsResponse>("/api/labels");
}

export function createLabel(params: {
  name: string;
  color?: string;
}): Promise<SessionLabel> {
  const payload: { name: string; color?: string } = { name: params.name };
  if (params.color !== undefined && params.color.trim().length > 0) {
    payload.color = params.color.trim();
  }
  return requestJson<SessionLabel>("/api/labels", {
    method: "POST",
    body: JSON.stringify(payload),
  });
}

export function updateLabel(
  labelId: string,
  params: { name: string; color: string }
): Promise<SessionLabel> {
  return requestJson<SessionLabel>(
    `/api/labels/${encodeURIComponent(labelId)}`,
    {
      method: "PUT",
      body: JSON.stringify({
        name: params.name,
        color: params.color,
      }),
    }
  );
}

export function deleteLabel(labelId: string): Promise<OkResponse> {
  return requestJson<OkResponse>(`/api/labels/${encodeURIComponent(labelId)}`, {
    method: "DELETE",
  });
}

export function renameSession(
  sessionId: string,
  title: string
): Promise<Session> {
  return requestJson<Session>(
    `/api/sessions/${encodeURIComponent(sessionId)}/title`,
    {
      method: "PUT",
      body: JSON.stringify({ title }),
    }
  );
}

export function pinSession(
  sessionId: string,
  pinned: boolean
): Promise<Session> {
  return requestJson<Session>(
    `/api/sessions/${encodeURIComponent(sessionId)}/pin`,
    {
      method: "PUT",
      body: JSON.stringify({ pinned }),
    }
  );
}

export function setSessionLifecycle(
  sessionId: string,
  state: SessionLifecycleState | ""
): Promise<Session> {
  return requestJson<Session>(
    `/api/sessions/${encodeURIComponent(sessionId)}/lifecycle`,
    {
      method: "PUT",
      body: JSON.stringify({ state }),
    }
  );
}

export function setSessionLabels(
  sessionId: string,
  labelIds: string[]
): Promise<Session> {
  return requestJson<Session>(
    `/api/sessions/${encodeURIComponent(sessionId)}/labels`,
    {
      method: "PUT",
      body: JSON.stringify({ labelIds }),
    }
  );
}

export function moveSessionProject(
  sessionId: string,
  target: { projectId?: string; workspacePath?: string }
): Promise<Session> {
  const payload: { projectId?: string; workspacePath?: string } = {};
  if (target.projectId !== undefined && target.projectId.trim().length > 0) {
    payload.projectId = target.projectId.trim();
  }
  if (
    target.workspacePath !== undefined &&
    target.workspacePath.trim().length > 0
  ) {
    payload.workspacePath = target.workspacePath.trim();
  }
  return requestJson<Session>(
    `/api/sessions/${encodeURIComponent(sessionId)}/project`,
    {
      method: "PUT",
      body: JSON.stringify(payload),
    }
  );
}

export function deleteSession(
  sessionId: string
): Promise<DeleteSessionResponse> {
  return requestJson<DeleteSessionResponse>(
    `/api/sessions/${encodeURIComponent(sessionId)}`,
    { method: "DELETE" }
  );
}

export function fetchGroups(): Promise<GroupsResponse> {
  return requestJson<GroupsResponse>("/api/groups");
}

export function createGroup(params: {
  projectId: string;
  name: string;
  sessionIds?: string[];
}): Promise<SessionGroup> {
  const payload: {
    projectId: string;
    name: string;
    sessionIds?: string[];
  } = {
    projectId: params.projectId,
    name: params.name,
  };
  if (params.sessionIds !== undefined) {
    payload.sessionIds = params.sessionIds;
  }
  return requestJson<SessionGroup>("/api/groups", {
    method: "POST",
    body: JSON.stringify(payload),
  });
}

export function renameGroup(
  groupId: string,
  name: string
): Promise<SessionGroup> {
  return requestJson<SessionGroup>(
    `/api/groups/${encodeURIComponent(groupId)}`,
    {
      method: "PUT",
      body: JSON.stringify({ name }),
    }
  );
}

export function deleteGroup(groupId: string): Promise<OkResponse> {
  return requestJson<OkResponse>(
    `/api/groups/${encodeURIComponent(groupId)}`,
    {
      method: "DELETE",
    }
  );
}

export function setGroupSessions(
  groupId: string,
  sessionIds: string[]
): Promise<SetGroupSessionsResponse> {
  return requestJson<SetGroupSessionsResponse>(
    `/api/groups/${encodeURIComponent(groupId)}/sessions`,
    {
      method: "PUT",
      body: JSON.stringify({ sessionIds }),
    }
  );
}

export function setSessionGroup(
  sessionId: string,
  groupId: string
): Promise<Session> {
  return requestJson<Session>(
    `/api/sessions/${encodeURIComponent(sessionId)}/group`,
    {
      method: "PUT",
      body: JSON.stringify({ groupId }),
    }
  );
}

export function setSessionParent(
  sessionId: string,
  parentSessionId: string
): Promise<Session> {
  return requestJson<Session>(
    `/api/sessions/${encodeURIComponent(sessionId)}/parent`,
    {
      method: "PUT",
      body: JSON.stringify({ parentSessionId }),
    }
  );
}

export function getSessionDiff(sessionId: string): Promise<SessionDiffSummary> {
  return requestJson<SessionDiffSummary>(
    `/api/sessions/${encodeURIComponent(sessionId)}/diff`
  );
}

export function getSessionFileDiff(
  sessionId: string,
  path: string
): Promise<SessionFileDiff> {
  const params = new URLSearchParams({ path });
  return requestJson<SessionFileDiff>(
    `/api/sessions/${encodeURIComponent(sessionId)}/diff/file?${params.toString()}`
  );
}

export function decidePermission(
  permId: string,
  allow: boolean,
  opts?: { reason?: string; answers?: AskQuestionAnswer[] }
): Promise<OkResponse> {
  const payload: {
    allow: boolean;
    reason?: string;
    answers?: AskQuestionAnswer[];
  } = { allow };
  if (opts?.reason !== undefined && opts.reason.trim().length > 0) {
    payload.reason = opts.reason;
  }
  if (opts?.answers !== undefined) {
    payload.answers = opts.answers;
  }
  return requestJson<OkResponse>(
    `/api/permissions/${encodeURIComponent(permId)}/decide`,
    {
      method: "POST",
      body: JSON.stringify(payload),
    }
  );
}

export function setKeepAwake(enabled: boolean): Promise<KeepAwakeResponse> {
  return requestJson<KeepAwakeResponse>("/api/settings/keep-awake", {
    method: "POST",
    body: JSON.stringify({ enabled }),
  });
}

export function setRemoteIntercept(
  enabled: boolean
): Promise<RemoteInterceptResponse> {
  return requestJson<RemoteInterceptResponse>(
    "/api/settings/remote-intercept",
    {
      method: "POST",
      body: JSON.stringify({ enabled }),
    }
  );
}

export function setAutoApprove(
  scope: AutoApproveScope,
  enabled: boolean,
  target?: string
): Promise<AutoApproveResponse> {
  const payload: {
    scope: AutoApproveScope;
    enabled: boolean;
    target?: string;
  } = { scope, enabled };
  if (target !== undefined) {
    payload.target = target;
  }
  return requestJson<AutoApproveResponse>("/api/settings/auto-approve", {
    method: "POST",
    body: JSON.stringify(payload),
  });
}

export function getVapidPublicKey(): Promise<VapidPublicKeyResponse> {
  return requestJson<VapidPublicKeyResponse>("/api/push/vapid-public-key");
}

export function subscribePush(
  sub: PushSubscriptionPayload
): Promise<OkResponse> {
  return requestJson<OkResponse>("/api/push/subscribe", {
    method: "POST",
    body: JSON.stringify(sub),
  });
}

export function unsubscribePush(endpoint: string): Promise<OkResponse> {
  return requestJson<OkResponse>("/api/push/unsubscribe", {
    method: "POST",
    body: JSON.stringify({ endpoint }),
  });
}

export function sendTestPush(): Promise<PushTestResponse> {
  return requestJson<PushTestResponse>("/api/push/test", {
    method: "POST",
  });
}

export function reportPushPresence(
  endpoint: string,
  visible: boolean
): Promise<OkResponse> {
  return requestJson<OkResponse>("/api/push/presence", {
    method: "POST",
    body: JSON.stringify({ endpoint, visible }),
    keepalive: !visible,
  });
}

export function listWorkflowTemplates(): Promise<WorkflowTemplatesResponse> {
  return requestJson<WorkflowTemplatesResponse>("/api/workflows/templates");
}

export function getWorkflowTemplate(id: string): Promise<WorkflowTemplate> {
  return requestJson<WorkflowTemplate>(
    `/api/workflows/templates/${encodeURIComponent(id)}`
  );
}

export function createWorkflowTemplate(
  input: WorkflowTemplateInput
): Promise<WorkflowTemplate> {
  return requestJson<WorkflowTemplate>("/api/workflows/templates", {
    method: "POST",
    body: JSON.stringify(input),
  });
}

export function updateWorkflowTemplate(
  id: string,
  input: WorkflowTemplateInput
): Promise<WorkflowTemplate> {
  return requestJson<WorkflowTemplate>(
    `/api/workflows/templates/${encodeURIComponent(id)}`,
    {
      method: "PATCH",
      body: JSON.stringify(input),
    }
  );
}

export function deleteWorkflowTemplate(id: string): Promise<OkResponse> {
  return requestJson<OkResponse>(
    `/api/workflows/templates/${encodeURIComponent(id)}`,
    { method: "DELETE" }
  );
}

export function listWorkflowRuns(params?: {
  status?: string;
  project?: string;
  sessionId?: string;
}): Promise<WorkflowRunsResponse> {
  const qs = new URLSearchParams();
  if (params?.status?.trim()) qs.set("status", params.status.trim());
  if (params?.project?.trim()) qs.set("project", params.project.trim());
  if (params?.sessionId?.trim()) qs.set("sessionId", params.sessionId.trim());
  const query = qs.toString();
  return requestJson<WorkflowRunsResponse>(
    query ? `/api/workflows/runs?${query}` : "/api/workflows/runs"
  );
}

export function getWorkflowRun(id: string): Promise<WorkflowRun> {
  return requestJson<WorkflowRun>(
    `/api/workflows/runs/${encodeURIComponent(id)}`
  );
}

export function startWorkflowRun(
  input: StartWorkflowRunInput
): Promise<WorkflowRun> {
  return requestJson<WorkflowRun>("/api/workflows/runs", {
    method: "POST",
    body: JSON.stringify(input),
  });
}

export function updateWorkflowRunProject(
  id: string,
  input: UpdateWorkflowRunProjectInput
): Promise<WorkflowRun> {
  return requestJson<WorkflowRun>(
    `/api/workflows/runs/${encodeURIComponent(id)}`,
    {
      method: "PATCH",
      body: JSON.stringify(input),
    }
  );
}

export function updateWorkflowRunSteps(
  id: string,
  steps: WorkflowStepSpec[]
): Promise<WorkflowRun> {
  return requestJson<WorkflowRun>(
    `/api/workflows/runs/${encodeURIComponent(id)}/steps`,
    {
      method: "PATCH",
      body: JSON.stringify({ steps }),
    }
  );
}

export function deleteWorkflowRun(id: string): Promise<OkResponse> {
  return requestJson<OkResponse>(
    `/api/workflows/runs/${encodeURIComponent(id)}`,
    { method: "DELETE" }
  );
}

export function pauseWorkflowRun(id: string): Promise<WorkflowRun> {
  return requestJson<WorkflowRun>(
    `/api/workflows/runs/${encodeURIComponent(id)}/pause`,
    { method: "POST" }
  );
}

export function resumeWorkflowRun(
  id: string,
  input?: ResumeWorkflowRunInput
): Promise<WorkflowRun> {
  return requestJson<WorkflowRun>(
    `/api/workflows/runs/${encodeURIComponent(id)}/resume`,
    {
      method: "POST",
      body: JSON.stringify(input ?? {}),
    }
  );
}

export function decideWorkflowCheckpoint(
  id: string,
  input: CheckpointDecisionInput
): Promise<WorkflowRun> {
  return requestJson<WorkflowRun>(
    `/api/workflows/runs/${encodeURIComponent(id)}/checkpoint`,
    {
      method: "POST",
      body: JSON.stringify(input),
    }
  );
}

export function cancelWorkflowRun(
  id: string,
  input?: CancelWorkflowRunInput
): Promise<WorkflowRun> {
  return requestJson<WorkflowRun>(
    `/api/workflows/runs/${encodeURIComponent(id)}/cancel`,
    {
      method: "POST",
      body: JSON.stringify(input ?? {}),
    }
  );
}

export function setWorkflowRunAutoApprove(
  id: string,
  enabled: boolean
): Promise<WorkflowRun> {
  return requestJson<WorkflowRun>(
    `/api/workflows/runs/${encodeURIComponent(id)}/auto-approve`,
    {
      method: "POST",
      body: JSON.stringify({ enabled }),
    }
  );
}

export function listAutomations(params?: {
  enabled?: boolean;
  project?: string;
}): Promise<AutomationJob[]> {
  const qs = new URLSearchParams();
  if (params?.enabled !== undefined) {
    qs.set("enabled", params.enabled ? "true" : "false");
  }
  if (params?.project?.trim()) {
    qs.set("project", params.project.trim());
  }
  const query = qs.toString();
  return requestJson<AutomationsResponse>(
    query ? `/api/automations?${query}` : "/api/automations"
  ).then((res) => res.jobs ?? []);
}

export function getAutomation(id: string): Promise<AutomationJobDetailResponse> {
  return requestJson<AutomationJobDetailResponse>(
    `/api/automations/${encodeURIComponent(id)}`
  );
}

export function createAutomation(
  input: AutomationJobInput
): Promise<AutomationJob> {
  return requestJson<AutomationJob>("/api/automations", {
    method: "POST",
    body: JSON.stringify(input),
  });
}

export function updateAutomation(
  id: string,
  patch: AutomationJobPatch
): Promise<AutomationJob> {
  return requestJson<AutomationJob>(
    `/api/automations/${encodeURIComponent(id)}`,
    {
      method: "PATCH",
      body: JSON.stringify(patch),
    }
  );
}

export function deleteAutomation(id: string): Promise<OkResponse> {
  return requestJson<OkResponse>(
    `/api/automations/${encodeURIComponent(id)}`,
    { method: "DELETE" }
  );
}

export function runAutomationNow(id: string): Promise<AutomationRun> {
  return requestJson<AutomationRun>(
    `/api/automations/${encodeURIComponent(id)}/run`,
    { method: "POST" }
  );
}

export function listAutomationRuns(params?: {
  jobId?: string;
  limit?: number;
}): Promise<AutomationRun[]> {
  const qs = new URLSearchParams();
  if (params?.jobId?.trim()) {
    qs.set("jobId", params.jobId.trim());
  }
  if (params?.limit !== undefined) {
    qs.set("limit", String(params.limit));
  }
  const query = qs.toString();
  return requestJson<AutomationRunsResponse>(
    query ? `/api/automations/runs?${query}` : "/api/automations/runs"
  ).then((res) => res.runs ?? []);
}

// ---------------------------------------------------------------------------
// Prompt attachments & workspace files (Stage 2E-1)
// ---------------------------------------------------------------------------

/** Uploads a device file as a draft prompt attachment (multipart/form-data). */
export async function uploadAttachment(file: File): Promise<PromptAttachment> {
  const formData = new FormData();
  formData.append("file", file);
  // Do NOT set Content-Type manually — the browser must attach the multipart boundary.
  return requestJson<PromptAttachment>("/api/attachments", {
    method: "POST",
    body: formData,
  });
}

/** Deletes a draft (unbound) attachment. Bound attachments return 409. */
export function deleteAttachment(id: string): Promise<OkResponse> {
  return requestJson<OkResponse>(
    `/api/attachments/${encodeURIComponent(id)}`,
    { method: "DELETE" }
  );
}

/** Lists workspace files for the `@` mention picker. */
export function listWorkspaceFiles(params: {
  workspacePath?: string;
  sessionId?: string;
  q?: string;
  limit?: number;
}): Promise<WorkspaceFilesResponse> {
  const qs = new URLSearchParams();
  const workspacePath = params.workspacePath?.trim() ?? "";
  const sessionId = params.sessionId?.trim() ?? "";
  if (workspacePath) qs.set("workspacePath", workspacePath);
  if (sessionId) qs.set("sessionId", sessionId);
  if (params.q !== undefined && params.q !== "") qs.set("q", params.q);
  if (params.limit !== undefined) qs.set("limit", String(params.limit));
  const query = qs.toString();
  return requestJson<WorkspaceFilesResponse>(
    query ? `/api/workspace-files?${query}` : "/api/workspace-files"
  );
}

/**
 * Builds the authenticated content URL for an attachment thumbnail/preview.
 * Authentication rides on the HttpOnly `agent_desk_token` cookie
 * (`credentials: "same-origin"`), so no token is ever embedded in the query.
 * Returns `null` for workspace non-image files or missing identifiers.
 */
export function buildAttachmentContentUrl(
  attachment: PromptAttachment,
  opts: { workspacePath?: string; sessionId?: string } = {}
): string | null {
  if (attachment.kind === "upload") {
    const id = String(attachment.id || "").trim();
    if (!id) return null;
    return `/api/attachments/${encodeURIComponent(id)}/content`;
  }

  if (attachment.kind === "workspace") {
    if (!attachment.isImage) return null;
    const relPath = String(attachment.relPath || "").trim();
    if (!relPath) return null;
    const workspacePath = String(opts.workspacePath || "").trim();
    const sessionId = String(opts.sessionId || "").trim();
    if (!workspacePath && !sessionId) return null;
    const params = new URLSearchParams();
    if (workspacePath) {
      params.set("workspacePath", workspacePath);
    } else {
      params.set("sessionId", sessionId);
    }
    params.set("relPath", relPath);
    return `/api/workspace-files/content?${params.toString()}`;
  }

  return null;
}

export interface WsConnectionHandle {
  close: () => void;
}

export interface ConnectWebSocketOptions {
  onMessage: (message: WsServerMessage) => void;
  onStatusChange: (status: WsConnectionStatus) => void;
}

const INITIAL_BACKOFF_MS = 1000;
const MAX_BACKOFF_MS = 10000;

export function connectWebSocket(
  options: ConnectWebSocketOptions
): WsConnectionHandle {
  let closed = false;
  let ws: WebSocket | null = null;
  let retryTimer: number | null = null;
  let backoffMs = INITIAL_BACKOFF_MS;
  let hasConnectedOnce = false;

  const clearRetryTimer = () => {
    if (retryTimer !== null) {
      window.clearTimeout(retryTimer);
      retryTimer = null;
    }
  };

  const buildWsUrl = () => {
    const protocol = window.location.protocol === "https:" ? "wss:" : "ws:";
    return `${protocol}//${window.location.host}/ws`;
  };

  const scheduleReconnect = () => {
    if (closed) return;
    clearRetryTimer();
    options.onStatusChange(hasConnectedOnce ? "reconnecting" : "connecting");
    const delay = backoffMs;
    backoffMs = Math.min(backoffMs * 2, MAX_BACKOFF_MS);
    retryTimer = window.setTimeout(() => {
      retryTimer = null;
      openSocket();
    }, delay);
  };

  const openSocket = () => {
    if (closed) return;
    clearRetryTimer();
    if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) {
      return;
    }

    options.onStatusChange(hasConnectedOnce ? "reconnecting" : "connecting");

    let socket: WebSocket;
    try {
      socket = new WebSocket(buildWsUrl());
    } catch {
      scheduleReconnect();
      return;
    }
    ws = socket;

    socket.onopen = () => {
      if (closed || ws !== socket) return;
      hasConnectedOnce = true;
      backoffMs = INITIAL_BACKOFF_MS;
      options.onStatusChange("connected");
    };

    socket.onmessage = (event) => {
      if (closed || ws !== socket) return;
      if (typeof event.data !== "string") return;
      try {
        const parsed = JSON.parse(event.data) as WsServerMessage;
        if (parsed && typeof parsed.type === "string") {
          options.onMessage(parsed);
        }
      } catch {
        // Ignore malformed server frames.
      }
    };

    socket.onerror = () => {
      // Let onclose handle backoff scheduling.
    };

    socket.onclose = () => {
      if (ws === socket) {
        ws = null;
      }
      if (closed) {
        options.onStatusChange("disconnected");
        return;
      }
      scheduleReconnect();
    };
  };

  const reconnectNowIfNeeded = () => {
    if (closed) return;
    if (document.visibilityState === "hidden") return;
    if (!ws || ws.readyState === WebSocket.CLOSED || ws.readyState === WebSocket.CLOSING) {
      backoffMs = INITIAL_BACKOFF_MS;
      openSocket();
    }
  };

  const handleVisibilityChange = () => {
    if (document.visibilityState === "visible") {
      reconnectNowIfNeeded();
    }
  };

  const handleOnline = () => {
    reconnectNowIfNeeded();
  };

  document.addEventListener("visibilitychange", handleVisibilityChange);
  window.addEventListener("online", handleOnline);

  openSocket();

  return {
    close: () => {
      closed = true;
      clearRetryTimer();
      document.removeEventListener("visibilitychange", handleVisibilityChange);
      window.removeEventListener("online", handleOnline);
      if (ws) {
        try {
          ws.close();
        } catch {
          // Ignore close errors.
        }
        ws = null;
      }
      options.onStatusChange("disconnected");
    },
  };
}

export async function listFsDirs(path?: string): Promise<DirListing> {
  const qs =
    path && path.trim().length > 0
      ? `?path=${encodeURIComponent(path.trim())}`
      : "";
  return requestJson<DirListing>(`/api/fs/dirs${qs}`);
}

export async function importLocalProject(
  path: string
): Promise<{ project: Project }> {
  return requestJson<{ project: Project }>("/api/projects/import-local", {
    method: "POST",
    body: JSON.stringify({ path }),
  });
}

export async function createLocalProject(input: {
  name: string;
  parentDir: string;
  initGit: boolean;
}): Promise<{ project: Project }> {
  return requestJson<{ project: Project }>("/api/projects/create-local", {
    method: "POST",
    body: JSON.stringify(input),
  });
}

export async function cloneGitProject(input: {
  url: string;
  parentDir: string;
  folderName?: string;
  token?: string;
  gitAccountId?: string;
}): Promise<{ job: ProjectCloneJob }> {
  return requestJson<{ job: ProjectCloneJob }>("/api/projects/clone", {
    method: "POST",
    body: JSON.stringify(input),
  });
}

export async function unregisterProject(projectId: string): Promise<OkResponse> {
  return requestJson<OkResponse>(
    `/api/projects/${encodeURIComponent(projectId)}`,
    { method: "DELETE" }
  );
}

export async function hideProject(input: {
  projectName: string;
  workspacePath: string;
}): Promise<OkResponse> {
  return requestJson<OkResponse>("/api/projects/delete", {
    method: "POST",
    body: JSON.stringify(input),
  });
}

export async function unhideProject(input: {
  projectName: string;
  workspacePath?: string;
}): Promise<OkResponse> {
  return requestJson<OkResponse>("/api/projects/unhide", {
    method: "POST",
    body: JSON.stringify(input),
  });
}

export async function cleanIdleProjects(): Promise<{
  ok: boolean;
  cleaned: number;
  hiddenProjects: string[];
}> {
  return requestJson<{
    ok: boolean;
    cleaned: number;
    hiddenProjects: string[];
  }>("/api/projects/clean", { method: "POST" });
}

export async function updateDefaultWorkspaceDir(
  path: string
): Promise<{ defaultWorkspaceDir: string }> {
  return requestJson<{ defaultWorkspaceDir: string }>(
    "/api/settings/workspace-dir",
    {
      method: "PATCH",
      body: JSON.stringify({ path }),
    }
  );
}

export async function refreshEditors(): Promise<EditorsSnapshot> {
  return requestJson<EditorsSnapshot>("/api/editors/refresh", {
    method: "POST",
  });
}

export async function setDefaultEditor(
  editorId: string
): Promise<EditorsSnapshot> {
  return requestJson<EditorsSnapshot>("/api/settings/default-editor", {
    method: "PUT",
    body: JSON.stringify({ editorId }),
  });
}

export async function openInEditor(input: {
  targetType: "file" | "project";
  sessionId?: string;
  path?: string;
  workspacePath?: string;
  line?: number;
  editorId?: string;
}): Promise<{
  ok: boolean;
  editorId: string;
  editorName: string;
  openedPath: string;
}> {
  return requestJson("/api/editors/open", {
    method: "POST",
    body: JSON.stringify(input),
  });
}

export async function openProjectFolder(input: {
  sessionId?: string;
  workspacePath?: string;
}): Promise<{ ok: boolean; openedPath: string }> {
  return requestJson("/api/editors/open-folder", {
    method: "POST",
    body: JSON.stringify(input),
  });
}

// --- Stage 5B: GitHub & GitLab PR/MR (GitForge) ---

export async function listGitAccounts(): Promise<GitAccountPublic[]> {
  const res = await requestJson<{ accounts: GitAccountPublic[] }>(
    "/api/git/accounts"
  );
  return res.accounts ?? [];
}

export async function addGitAccount(input: {
  provider: GitProvider;
  label: string;
  baseUrl?: string;
  token: string;
}): Promise<GitAccountPublic> {
  return requestJson<GitAccountPublic>("/api/git/accounts", {
    method: "POST",
    body: JSON.stringify(input),
  });
}

export async function updateGitAccount(
  accountId: string,
  input: { label?: string; token?: string }
): Promise<GitAccountPublic> {
  return requestJson<GitAccountPublic>(
    `/api/git/accounts/${encodeURIComponent(accountId)}`,
    {
      method: "PATCH",
      body: JSON.stringify(input),
    }
  );
}

export async function deleteGitAccount(accountId: string): Promise<OkResponse> {
  return requestJson<OkResponse>(
    `/api/git/accounts/${encodeURIComponent(accountId)}`,
    { method: "DELETE" }
  );
}

export async function listRemoteRepos(
  accountId: string,
  query?: string
): Promise<RemoteRepoCandidate[]> {
  const params = new URLSearchParams();
  if (query && query.trim()) params.set("q", query.trim());
  const qs = params.toString();
  const res = await requestJson<{ repos: RemoteRepoCandidate[] }>(
    `/api/git/accounts/${encodeURIComponent(accountId)}/remote-repos${qs ? `?${qs}` : ""}`
  );
  return res.repos ?? [];
}

export async function listGitNamespaces(
  accountId: string
): Promise<GitNamespace[]> {
  const res = await requestJson<{ namespaces: GitNamespace[] }>(
    `/api/git/accounts/${encodeURIComponent(accountId)}/namespaces`
  );
  return res.namespaces ?? [];
}

export async function createRemoteRepo(
  accountId: string,
  input: CreateRemoteRepoInput
): Promise<CreatedRemoteRepo> {
  return requestJson<CreatedRemoteRepo>(
    `/api/git/accounts/${encodeURIComponent(accountId)}/repos`,
    {
      method: "POST",
      body: JSON.stringify(input),
    }
  );
}

export async function listWatchedRepos(): Promise<WatchedRepo[]> {
  const res = await requestJson<{ repos: WatchedRepo[] }>("/api/git/repos");
  return res.repos ?? [];
}

export async function addWatchedRepo(input: {
  accountId: string;
  fullName: string;
  notifyNewPr?: boolean;
}): Promise<WatchedRepo> {
  return requestJson<WatchedRepo>("/api/git/repos", {
    method: "POST",
    body: JSON.stringify(input),
  });
}

export async function updateWatchedRepo(
  repoId: string,
  notifyNewPr: boolean
): Promise<WatchedRepo> {
  return requestJson<WatchedRepo>(
    `/api/git/repos/${encodeURIComponent(repoId)}`,
    {
      method: "PATCH",
      body: JSON.stringify({ notifyNewPr }),
    }
  );
}

export async function deleteWatchedRepo(repoId: string): Promise<OkResponse> {
  return requestJson<OkResponse>(
    `/api/git/repos/${encodeURIComponent(repoId)}`,
    { method: "DELETE" }
  );
}

export async function listRepoBranches(
  repoId: string,
  query?: string
): Promise<RepoBranch[]> {
  const params = new URLSearchParams();
  if (query && query.trim()) params.set("q", query.trim());
  const qs = params.toString();
  const res = await requestJson<{ branches: RepoBranch[] }>(
    `/api/git/repos/${encodeURIComponent(repoId)}/branches${qs ? `?${qs}` : ""}`
  );
  return res.branches ?? [];
}

export async function listPullRequests(options?: {
  repoId?: string;
  state?: "open" | "merged" | "all";
  refresh?: boolean;
}): Promise<PullRequestSummary[]> {
  const params = new URLSearchParams();
  if (options?.repoId) params.set("repoId", options.repoId);
  if (options?.state) params.set("state", options.state);
  if (options?.refresh) params.set("refresh", "1");
  const qs = params.toString();
  const res = await requestJson<{ prs: PullRequestSummary[] }>(
    `/api/git/prs${qs ? `?${qs}` : ""}`
  );
  return res.prs ?? [];
}

export async function getPullRequestDetail(
  repoId: string,
  number: number
): Promise<PullRequestDetail> {
  return requestJson<PullRequestDetail>(
    `/api/git/prs/${encodeURIComponent(repoId)}/${number}`
  );
}

export async function getPullRequestFileDiff(
  repoId: string,
  number: number,
  path: string
): Promise<SessionFileDiff> {
  return requestJson<SessionFileDiff>(
    `/api/git/prs/${encodeURIComponent(repoId)}/${number}/diff?path=${encodeURIComponent(path)}`
  );
}

export async function commentPullRequest(
  repoId: string,
  number: number,
  body: string
): Promise<OkResponse> {
  return requestJson<OkResponse>(
    `/api/git/prs/${encodeURIComponent(repoId)}/${number}/comment`,
    {
      method: "POST",
      body: JSON.stringify({ body }),
    }
  );
}

export async function reviewPullRequest(
  repoId: string,
  number: number,
  input: PRReviewInput
): Promise<OkResponse> {
  return requestJson<OkResponse>(
    `/api/git/prs/${encodeURIComponent(repoId)}/${number}/review`,
    {
      method: "POST",
      body: JSON.stringify(input),
    }
  );
}

export async function mergePullRequest(
  repoId: string,
  number: number,
  input: PRMergeInput
): Promise<PRMergeResult> {
  return requestJson<PRMergeResult>(
    `/api/git/prs/${encodeURIComponent(repoId)}/${number}/merge`,
    {
      method: "POST",
      body: JSON.stringify(input),
    }
  );
}

export async function cherryPickPullRequest(
  repoId: string,
  number: number,
  input: PRCherryPickInput
): Promise<PRCherryPickResult> {
  return requestJson<PRCherryPickResult>(
    `/api/git/prs/${encodeURIComponent(repoId)}/${number}/cherry-pick`,
    {
      method: "POST",
      body: JSON.stringify(input),
    }
  );
}

// --- Project Git panel (core gitops) ---

function projectGitUrl(projectId: string, suffix: string): string {
  return `/api/projects/${encodeURIComponent(projectId)}/git/${suffix}`;
}

export function getGitStatus(projectId: string): Promise<GitRepoStatus> {
  return requestJson<GitRepoStatus>(projectGitUrl(projectId, "status"));
}

export function stageGitChanges(
  projectId: string,
  input: GitStageRequest
): Promise<GitRepoStatus> {
  return requestJson<GitRepoStatus>(projectGitUrl(projectId, "stage"), {
    method: "POST",
    body: JSON.stringify(input),
  });
}

export function unstageGitChanges(
  projectId: string,
  input: GitStageRequest
): Promise<GitRepoStatus> {
  return requestJson<GitRepoStatus>(projectGitUrl(projectId, "unstage"), {
    method: "POST",
    body: JSON.stringify(input),
  });
}

export function discardGitChanges(
  projectId: string,
  path: string
): Promise<GitRepoStatus> {
  return requestJson<GitRepoStatus>(projectGitUrl(projectId, "discard"), {
    method: "POST",
    body: JSON.stringify({ path }),
  });
}

export function stageGitHunk(
  projectId: string,
  path: string,
  hunk: DiffHunk
): Promise<GitRepoStatus> {
  return requestJson<GitRepoStatus>(projectGitUrl(projectId, "stage/hunk"), {
    method: "POST",
    body: JSON.stringify({ path, hunk }),
  });
}

export function unstageGitHunk(
  projectId: string,
  path: string,
  hunk: DiffHunk
): Promise<GitRepoStatus> {
  return requestJson<GitRepoStatus>(projectGitUrl(projectId, "unstage/hunk"), {
    method: "POST",
    body: JSON.stringify({ path, hunk }),
  });
}

export function discardGitHunk(
  projectId: string,
  path: string,
  hunk: DiffHunk
): Promise<GitRepoStatus> {
  return requestJson<GitRepoStatus>(projectGitUrl(projectId, "discard/hunk"), {
    method: "POST",
    body: JSON.stringify({ path, hunk }),
  });
}

export function commitGitChanges(
  projectId: string,
  message: string
): Promise<CommitOutcome> {
  return requestJson<CommitOutcome>(projectGitUrl(projectId, "commit"), {
    method: "POST",
    body: JSON.stringify({ message }),
  });
}

export function amendGitCommit(
  projectId: string,
  message: string
): Promise<AmendOutcome> {
  return requestJson<AmendOutcome>(projectGitUrl(projectId, "commit/amend"), {
    method: "POST",
    body: JSON.stringify({ message }),
  });
}

export function fetchGitRemote(projectId: string): Promise<FetchOutcome> {
  return requestJson<FetchOutcome>(projectGitUrl(projectId, "fetch"), {
    method: "POST",
  });
}

export function pullGit(projectId: string): Promise<PullOutcome> {
  return requestJson<PullOutcome>(projectGitUrl(projectId, "pull"), {
    method: "POST",
  });
}

export function pushGit(projectId: string): Promise<PushOutcome> {
  return requestJson<PushOutcome>(projectGitUrl(projectId, "push"), {
    method: "POST",
  });
}

export async function listGitBranches(projectId: string): Promise<BranchInfo[]> {
  const res = await requestJson<{ branches: BranchInfo[] }>(
    projectGitUrl(projectId, "branches")
  );
  return res.branches ?? [];
}

export function createGitBranch(
  projectId: string,
  input: GitCreateBranchInput
): Promise<BranchInfo> {
  return requestJson<BranchInfo>(projectGitUrl(projectId, "branches"), {
    method: "POST",
    body: JSON.stringify(input),
  });
}

export async function switchGitBranch(
  projectId: string,
  name: string
): Promise<SwitchGitBranchResult> {
  const headers = new Headers();
  headers.set("ngrok-skip-browser-warning", "true");
  headers.set("Content-Type", "application/json");
  const res = await fetch(projectGitUrl(projectId, "branches/switch"), {
    method: "POST",
    credentials: "same-origin",
    headers,
    body: JSON.stringify({ name }),
  });
  if (!res.ok) {
    let message = `HTTP ${res.status}`;
    let code: string | undefined;
    let parsed:
      | {
          error?: unknown;
          code?: unknown;
          status?: unknown;
          dirty?: unknown;
        }
      | undefined;
    try {
      parsed = (await res.json()) as {
        error?: unknown;
        code?: unknown;
        status?: unknown;
        dirty?: unknown;
      };
      if (typeof parsed.error === "string" && parsed.error.trim().length > 0) {
        message = parsed.error.trim();
      }
      if (typeof parsed.code === "string" && parsed.code.trim().length > 0) {
        code = parsed.code.trim();
      }
    } catch {
      parsed = undefined;
    }
    if (
      res.status === 409 &&
      parsed?.status === "dirtyTree" &&
      parsed.dirty !== null &&
      typeof parsed.dirty === "object"
    ) {
      return parsed as unknown as SwitchGitBranchResult;
    }
    throw new ApiRequestError(res.status, message, code);
  }
  return (await res.json()) as SwitchGitBranchResult;
}

export function renameGitBranch(
  projectId: string,
  input: GitRenameBranchInput
): Promise<BranchInfo> {
  return requestJson<BranchInfo>(
    projectGitUrl(projectId, "branches/rename"),
    {
      method: "POST",
      body: JSON.stringify(input),
    }
  );
}

export function deleteGitBranch(
  projectId: string,
  input: GitDeleteBranchInput
): Promise<GitDeleteBranchResult> {
  return requestJson<GitDeleteBranchResult>(
    projectGitUrl(projectId, "branches/delete"),
    {
      method: "POST",
      body: JSON.stringify(input),
    }
  );
}

export async function listGitStashes(projectId: string): Promise<StashEntry[]> {
  const res = await requestJson<{ stashes: StashEntry[] }>(
    projectGitUrl(projectId, "stash")
  );
  return res.stashes ?? [];
}

export function pushGitStash(
  projectId: string,
  input: GitPushStashInput = {}
): Promise<GitPushStashResult> {
  return requestJson<GitPushStashResult>(
    projectGitUrl(projectId, "stash/push"),
    {
      method: "POST",
      body: JSON.stringify(input),
    }
  );
}

export function popGitStash(
  projectId: string,
  stashRef?: string
): Promise<OkResponse> {
  const clean = stashRef?.trim() ?? "";
  return requestJson<OkResponse>(projectGitUrl(projectId, "stash/pop"), {
    method: "POST",
    body: JSON.stringify(clean ? { ref: clean } : {}),
  });
}

export function dropGitStash(
  projectId: string,
  stashRef: string
): Promise<OkResponse> {
  return requestJson<OkResponse>(projectGitUrl(projectId, "stash/drop"), {
    method: "POST",
    body: JSON.stringify({ ref: stashRef }),
  });
}

export async function listGitGraph(
  projectId: string,
  query: GitGraphQuery = {}
): Promise<CommitGraphRow[]> {
  const params = new URLSearchParams();
  if (query.limit !== undefined) params.set("limit", String(query.limit));
  if (query.skip !== undefined) params.set("skip", String(query.skip));
  if (query.ref && query.ref.trim()) params.set("ref", query.ref.trim());
  if (query.search && query.search.trim()) {
    params.set("search", query.search.trim());
  }
  const qs = params.toString();
  const res = await requestJson<{ commits: CommitGraphRow[] }>(
    `${projectGitUrl(projectId, "graph")}${qs ? `?${qs}` : ""}`
  );
  return res.commits ?? [];
}

export function getGitCommitDiff(
  projectId: string,
  sha: string
): Promise<CommitDiff> {
  return requestJson<CommitDiff>(
    projectGitUrl(projectId, `commits/${encodeURIComponent(sha)}/diff`)
  );
}

/**
 * Loads the project's working-tree diff summary (staged/unstaged/untracked file lists).
 */
export function getProjectGitChanges(
  projectId: string
): Promise<SessionDiffSummary> {
  return requestJson<SessionDiffSummary>(projectGitUrl(projectId, "diff"));
}

/**
 * Loads a single file's parsed diff for a project working-tree group.
 */
export function getProjectGitFileDiff(
  projectId: string,
  path: string,
  options?: { group?: DiffFileGroup; oldPath?: string }
): Promise<SessionFileDiff> {
  const params = new URLSearchParams({ path });
  if (options?.group) params.set("group", options.group);
  if (options?.oldPath?.trim()) params.set("oldPath", options.oldPath.trim());
  return requestJson<SessionFileDiff>(
    projectGitUrl(projectId, `diff/file?${params.toString()}`)
  );
}

// --- Stage 5C: Extensions (Custom Subagents, Skills & Model Bindings, MCP Servers) ---

export function fetchExtensionsSnapshot(): Promise<ExtensionsSnapshot> {
  return requestJson<ExtensionsSnapshot>("/api/extensions");
}

export function rescanExtensions(): Promise<ExtensionsSnapshot> {
  return requestJson<ExtensionsSnapshot>("/api/extensions/rescan", {
    method: "POST",
  });
}

export function createCustomSubagent(
  input: SubagentInput
): Promise<{ subagent: CustomSubagent }> {
  return requestJson<{ subagent: CustomSubagent }>("/api/extensions/subagents", {
    method: "POST",
    body: JSON.stringify(input),
  });
}

export function updateCustomSubagent(
  id: string,
  input: SubagentInput
): Promise<{ subagent: CustomSubagent }> {
  return requestJson<{ subagent: CustomSubagent }>(
    `/api/extensions/subagents/${encodeURIComponent(id)}`,
    {
      method: "PUT",
      body: JSON.stringify(input),
    }
  );
}

export function deleteCustomSubagent(id: string): Promise<OkResponse> {
  return requestJson<OkResponse>(
    `/api/extensions/subagents/${encodeURIComponent(id)}`,
    { method: "DELETE" }
  );
}

export function syncCustomSubagent(
  id: string,
  forceAdopt = false
): Promise<{ subagent: CustomSubagent }> {
  return requestJson<{ subagent: CustomSubagent }>(
    `/api/extensions/subagents/${encodeURIComponent(id)}/sync`,
    {
      method: "POST",
      body: JSON.stringify({ forceAdopt }),
    }
  );
}

export function importExternalSubagent(input: {
  id?: string;
  externalId?: string;
  sourcePath?: string;
  handle?: string;
  name?: string;
  permissionMode?: string;
  modelBinding?: ExtensionModelBinding;
  syncTargets?: ExtensionSyncTargets;
  forceAdopt?: boolean;
}): Promise<{ subagent: CustomSubagent }> {
  return requestJson<{ subagent: CustomSubagent }>(
    "/api/extensions/subagents/import",
    {
      method: "POST",
      body: JSON.stringify(input),
    }
  );
}

export function createSkill(input: {
  slug: string;
  description: string;
  body: string;
  scope: ExtensionScope;
  projectId?: string;
  workspacePath?: string;
  modelBinding: ExtensionModelBinding;
  syncTargets?: ExtensionSyncTargets;
}): Promise<{ skill: ExtensionSkillRecord }> {
  return requestJson<{ skill: ExtensionSkillRecord }>(
    "/api/extensions/skills",
    {
      method: "POST",
      body: JSON.stringify(input),
    }
  );
}

export function updateSkill(input: {
  path: string;
  description: string;
  body: string;
  modelBinding: ExtensionModelBinding;
  syncTargets?: ExtensionSyncTargets;
}): Promise<{ skill: ExtensionSkillRecord }> {
  return requestJson<{ skill: ExtensionSkillRecord }>(
    "/api/extensions/skills",
    {
      method: "PUT",
      body: JSON.stringify(input),
    }
  );
}

export function deleteSkill(skillPath: string): Promise<OkResponse> {
  return requestJson<OkResponse>(
    `/api/extensions/skills?path=${encodeURIComponent(skillPath)}`,
    { method: "DELETE" }
  );
}

export function readSkillContent(skillPath: string): Promise<SkillContentResult> {
  return requestJson<SkillContentResult>(
    `/api/extensions/skills/content?path=${encodeURIComponent(skillPath)}`
  );
}

export function updateSkillOverlay(input: {
  overlayKey?: string;
  scope: ExtensionScope;
  projectId?: string;
  workspacePath?: string;
  slug: string;
  modelBinding: ExtensionModelBinding;
  syncTargets?: ExtensionSyncTargets;
}): Promise<{ overlay: ManagedSkillOverlay }> {
  return requestJson<{ overlay: ManagedSkillOverlay }>(
    "/api/extensions/skills/overlay",
    {
      method: "PUT",
      body: JSON.stringify(input),
    }
  );
}

export function duplicateSkill(input: {
  sourcePath: string;
  sourceSlug?: string;
  targetSlug: string;
  targetScope: ExtensionScope;
  targetProjectId?: string;
  targetWorkspacePath?: string;
}): Promise<{ skill: ExtensionSkillRecord }> {
  return requestJson<{ skill: ExtensionSkillRecord }>(
    "/api/extensions/skills/duplicate",
    {
      method: "POST",
      body: JSON.stringify(input),
    }
  );
}

export function createMcpServer(
  input: MCPServerInput
): Promise<{ mcpServer: MCPServerPublic }> {
  return requestJson<{ mcpServer: MCPServerPublic }>("/api/extensions/mcp", {
    method: "POST",
    body: JSON.stringify(input),
  });
}

export function updateMcpServer(
  id: string,
  input: MCPServerInput
): Promise<{ mcpServer: MCPServerPublic }> {
  return requestJson<{ mcpServer: MCPServerPublic }>(
    `/api/extensions/mcp/${encodeURIComponent(id)}`,
    {
      method: "PUT",
      body: JSON.stringify(input),
    }
  );
}

export function deleteMcpServer(id: string): Promise<OkResponse> {
  return requestJson<OkResponse>(
    `/api/extensions/mcp/${encodeURIComponent(id)}`,
    { method: "DELETE" }
  );
}

export function syncMcpServer(
  id: string,
  opts?: { forceAdopt?: boolean; forceAdoptCli?: AgentType }
): Promise<{ mcpServer: MCPServerPublic }> {
  return requestJson<{ mcpServer: MCPServerPublic }>(
    `/api/extensions/mcp/${encodeURIComponent(id)}/sync`,
    {
      method: "POST",
      body: JSON.stringify(opts ?? {}),
    }
  );
}

export function testMcpServer(
  id: string
): Promise<{ result: MCPTestResult; mcpServer: MCPServerPublic }> {
  return requestJson<{ result: MCPTestResult; mcpServer: MCPServerPublic }>(
    `/api/extensions/mcp/${encodeURIComponent(id)}/test`,
    { method: "POST" }
  );
}

export function testMcpDraft(input: {
  sourceServerId?: string;
  name?: string;
  transport: MCPTransport;
  command?: string;
  args?: string[];
  envEntries?: SecretKVInput[];
  url?: string;
  headerEntries?: SecretKVInput[];
}): Promise<{ result: MCPTestResult }> {
  return requestJson<{ result: MCPTestResult }>(
    "/api/extensions/mcp/test-draft",
    {
      method: "POST",
      body: JSON.stringify(input),
    }
  );
}

export function importMcpJson(input: {
  raw: string;
  scope: ExtensionScope;
  projectId?: string;
  workspacePath?: string;
  syncTargets?: ExtensionSyncTargets;
  dryRun?: boolean;
  forceAdopt?: boolean;
}): Promise<MCPImportJSONResult> {
  return requestJson<MCPImportJSONResult>("/api/extensions/mcp/import-json", {
    method: "POST",
    body: JSON.stringify(input),
  });
}

export function importExternalMcp(input: {
  id?: string;
  externalId?: string;
  sourcePath?: string;
  name?: string;
  envEntries?: SecretKVInput[];
  headerEntries?: SecretKVInput[];
  syncTargets?: ExtensionSyncTargets;
}): Promise<{ mcpServer: MCPServerPublic }> {
  return requestJson<{ mcpServer: MCPServerPublic }>(
    "/api/extensions/mcp/import-external",
    {
      method: "POST",
      body: JSON.stringify(input),
    }
  );
}

export class MarkdownConflictError extends ApiError {
  readonly current: SessionMarkdownContentResponse;

  constructor(current: SessionMarkdownContentResponse, message = "File modified on disk") {
    super(409, message, "conflict");
    this.name = "MarkdownConflictError";
    this.current = current;
  }
}

export function listSessionMarkdownFiles(
  sessionId: string,
  kind?: "all" | SessionFileKind
): Promise<SessionMarkdownListResponse> {
  const qs = kind && kind !== "all" ? `?kind=${encodeURIComponent(kind)}` : "";
  return requestJson<SessionMarkdownListResponse>(
    `/api/sessions/${encodeURIComponent(sessionId)}/markdown${qs}`
  );
}

export async function getSessionMarkdownFile(
  sessionId: string,
  path: string,
  ifNoneMatch?: string
): Promise<SessionMarkdownContentResponse | null> {
  const params = new URLSearchParams({ path });
  if (ifNoneMatch) params.set("ifNoneMatch", ifNoneMatch);
  const headers = new Headers();
  headers.set("ngrok-skip-browser-warning", "true");
  const res = await fetch(
    `/api/sessions/${encodeURIComponent(sessionId)}/markdown/file?${params.toString()}`,
    { credentials: "same-origin", headers }
  );
  if (res.status === 304) return null;
  if (!res.ok) {
    let message = `HTTP ${res.status}`;
    let code: string | undefined;
    try {
      const parsed = (await res.json()) as { error?: unknown; code?: unknown };
      if (typeof parsed.error === "string" && parsed.error.trim()) message = parsed.error.trim();
      if (typeof parsed.code === "string" && parsed.code.trim()) code = parsed.code.trim();
    } catch {
      // ignore
    }
    throw new ApiRequestError(res.status, message, code);
  }
  return (await res.json()) as SessionMarkdownContentResponse;
}

export async function saveSessionMarkdownFile(
  sessionId: string,
  req: SaveSessionMarkdownRequest
): Promise<SaveSessionMarkdownResponse> {
  const headers = new Headers({
    "Content-Type": "application/json",
    "ngrok-skip-browser-warning": "true",
  });
  const res = await fetch(
    `/api/sessions/${encodeURIComponent(sessionId)}/markdown/file`,
    {
      method: "PUT",
      credentials: "same-origin",
      headers,
      body: JSON.stringify(req),
    }
  );
  if (res.status === 409) {
    try {
      const parsed = (await res.json()) as {
        error?: string;
        current?: SessionMarkdownContentResponse;
      };
      if (parsed.current) {
        throw new MarkdownConflictError(parsed.current, parsed.error || "File modified on disk");
      }
    } catch (err) {
      if (err instanceof MarkdownConflictError) throw err;
    }
  }
  if (!res.ok) {
    let message = `HTTP ${res.status}`;
    let code: string | undefined;
    try {
      const parsed = (await res.json()) as { error?: unknown; code?: unknown };
      if (typeof parsed.error === "string" && parsed.error.trim()) message = parsed.error.trim();
      if (typeof parsed.code === "string" && parsed.code.trim()) code = parsed.code.trim();
    } catch {
      // ignore
    }
    throw new ApiRequestError(res.status, message, code);
  }
  return (await res.json()) as SaveSessionMarkdownResponse;
}

export function getSessionMarkdownFileGitChanges(
  sessionId: string,
  path: string
): Promise<FileLineChanges> {
  const params = new URLSearchParams({ path });
  return requestJson<FileLineChanges>(
    `/api/sessions/${encodeURIComponent(sessionId)}/markdown/file/git-changes?${params.toString()}`
  );
}

// --- Features & Tasks API ---

export function listFeatures(project?: string): Promise<FeaturesResponse> {
  const params = new URLSearchParams();
  if (project && project.trim().length > 0) {
    params.set("project", project.trim());
  }
  const qs = params.toString();
  return requestJson<FeaturesResponse>(qs ? `/api/features?${qs}` : "/api/features");
}

export function createFeature(input: CreateFeatureInput): Promise<FeatureView> {
  return requestJson<FeatureView>("/api/features", {
    method: "POST",
    body: JSON.stringify(input),
  });
}

export function getFeature(id: string): Promise<FeatureView> {
  return requestJson<FeatureView>(`/api/features/${encodeURIComponent(id)}`);
}

export function updateFeature(
  id: string,
  input: UpdateFeatureInput
): Promise<FeatureView> {
  return requestJson<FeatureView>(`/api/features/${encodeURIComponent(id)}`, {
    method: "PATCH",
    body: JSON.stringify(input),
  });
}

export function deleteFeature(id: string): Promise<OkResponse> {
  return requestJson<OkResponse>(`/api/features/${encodeURIComponent(id)}`, {
    method: "DELETE",
  });
}

export function planFeature(
  id: string,
  opts?: { note?: string }
): Promise<FeatureView> {
  return requestJson<FeatureView>(
    `/api/features/${encodeURIComponent(id)}/plan`,
    {
      method: "POST",
      body: JSON.stringify(opts ?? {}),
    }
  );
}

export function confirmFeature(id: string): Promise<FeatureView> {
  return requestJson<FeatureView>(
    `/api/features/${encodeURIComponent(id)}/confirm`,
    {
      method: "POST",
      body: JSON.stringify({}),
    }
  );
}

export function addFeatureTask(
  id: string,
  input: CreateTaskInput
): Promise<FeatureView> {
  return requestJson<FeatureView>(
    `/api/features/${encodeURIComponent(id)}/tasks`,
    {
      method: "POST",
      body: JSON.stringify(input),
    }
  );
}

export function updateFeatureTask(
  id: string,
  taskId: string,
  input: UpdateTaskInput
): Promise<FeatureView> {
  return requestJson<FeatureView>(
    `/api/features/${encodeURIComponent(id)}/tasks/${encodeURIComponent(taskId)}`,
    {
      method: "PATCH",
      body: JSON.stringify(input),
    }
  );
}

export function deleteFeatureTask(
  id: string,
  taskId: string
): Promise<FeatureView> {
  return requestJson<FeatureView>(
    `/api/features/${encodeURIComponent(id)}/tasks/${encodeURIComponent(taskId)}`,
    { method: "DELETE" }
  );
}

export function reorderFeatureTasks(
  id: string,
  taskIds: string[]
): Promise<FeatureView> {
  return requestJson<FeatureView>(
    `/api/features/${encodeURIComponent(id)}/tasks/reorder`,
    {
      method: "POST",
      body: JSON.stringify({ taskIds }),
    }
  );
}

export function runFeature(
  id: string,
  input?: RunFeatureInput
): Promise<FeatureView> {
  return requestJson<FeatureView>(
    `/api/features/${encodeURIComponent(id)}/run`,
    {
      method: "POST",
      body: JSON.stringify(input ?? {}),
    }
  );
}

export function runFeatureTask(
  id: string,
  taskId: string,
  input?: RunTaskInput
): Promise<FeatureView> {
  return requestJson<FeatureView>(
    `/api/features/${encodeURIComponent(id)}/tasks/${encodeURIComponent(taskId)}/run`,
    {
      method: "POST",
      body: JSON.stringify(input ?? {}),
    }
  );
}

export function pauseFeature(id: string): Promise<FeatureView> {
  return requestJson<FeatureView>(
    `/api/features/${encodeURIComponent(id)}/pause`,
    { method: "POST" }
  );
}

export function resumeFeature(
  id: string,
  input?: ResumeWorkflowRunInput
): Promise<FeatureView> {
  return requestJson<FeatureView>(
    `/api/features/${encodeURIComponent(id)}/resume`,
    {
      method: "POST",
      body: JSON.stringify(input ?? {}),
    }
  );
}

export function cancelFeature(
  id: string,
  input?: CancelWorkflowRunInput
): Promise<FeatureView> {
  return requestJson<FeatureView>(
    `/api/features/${encodeURIComponent(id)}/cancel`,
    {
      method: "POST",
      body: JSON.stringify(input ?? {}),
    }
  );
}

export function decideFeatureCheckpoint(
  id: string,
  input: CheckpointDecisionInput
): Promise<FeatureView> {
  return requestJson<FeatureView>(
    `/api/features/${encodeURIComponent(id)}/checkpoint`,
    {
      method: "POST",
      body: JSON.stringify(input),
    }
  );
}

// --- Notification Center REST API ---

export interface GetNotificationsParams {
  unread?: boolean;
  category?: NotificationCategory | "all";
  kind?: NotificationKind;
  limit?: number;
  beforeCreatedAtMs?: number;
  beforeId?: string;
}

export function getNotifications(
  params: GetNotificationsParams = {}
): Promise<NotificationsListResponse> {
  const qs = new URLSearchParams();
  if (params.unread !== undefined) {
    qs.set("unread", params.unread ? "true" : "false");
  }
  if (params.category && params.category !== "all") {
    qs.set("category", params.category);
  }
  if (params.kind) {
    qs.set("kind", params.kind);
  }
  if (params.limit !== undefined && Number.isFinite(params.limit)) {
    qs.set("limit", String(params.limit));
  }
  if (
    params.beforeCreatedAtMs !== undefined &&
    Number.isFinite(params.beforeCreatedAtMs)
  ) {
    qs.set("beforeCreatedAtMs", String(params.beforeCreatedAtMs));
  }
  const beforeId = params.beforeId?.trim();
  if (beforeId) {
    qs.set("beforeId", beforeId);
  }
  const query = qs.toString();
  return requestJson<NotificationsListResponse>(
    query ? `/api/notifications?${query}` : "/api/notifications"
  );
}

export function markNotificationRead(
  id: string
): Promise<MarkNotificationReadResponse> {
  return requestJson<MarkNotificationReadResponse>(
    `/api/notifications/${encodeURIComponent(id)}/read`,
    { method: "POST" }
  );
}

export function markAllNotificationsRead(): Promise<MarkAllNotificationsReadResponse> {
  return requestJson<MarkAllNotificationsReadResponse>(
    "/api/notifications/read-all",
    { method: "POST" }
  );
}

export function deleteNotification(
  id: string
): Promise<DeleteNotificationResponse> {
  return requestJson<DeleteNotificationResponse>(
    `/api/notifications/${encodeURIComponent(id)}`,
    { method: "DELETE" }
  );
}

export function clearNotifications(): Promise<ClearNotificationsResponse> {
  return requestJson<ClearNotificationsResponse>("/api/notifications", {
    method: "DELETE",
  });
}

export function getNotificationPreferences(): Promise<NotificationPreferencesResponse> {
  return requestJson<NotificationPreferencesResponse>(
    "/api/settings/notifications"
  );
}

export function updateNotificationPreferences(
  patch: NotificationPreferencesPatch
): Promise<NotificationPreferencesResponse> {
  return requestJson<NotificationPreferencesResponse>(
    "/api/settings/notifications",
    {
      method: "PUT",
      body: JSON.stringify(patch),
    }
  );
}
