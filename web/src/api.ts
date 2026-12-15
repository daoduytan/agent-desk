import {
  MAX_GROUP_NAME_CHARS,
  type AcceptedResponse,
  type AskQuestionAnswer,
  type AutoApproveResponse,
  type AutoApproveScope,
  type DeleteSessionResponse,
  type GroupsResponse,
  type HealthResponse,
  type KeepAwakeResponse,
  type LabelsResponse,
  type MessagesResponse,
  type OkResponse,
  type PushSubscriptionPayload,
  type PushTestResponse,
  type RemoteInterceptResponse,
  type Session,
  type SessionDiffSummary,
  type SessionFileDiff,
  type SessionGroup,
  type SessionLabel,
  type SessionLifecycleState,
  type SetGroupSessionsResponse,
  type SkillsResponse,
  type StateResponse,
  type StopSubagentResponse,
  type SubagentMessagesResponse,
  type VapidPublicKeyResponse,
  type WsConnectionStatus,
  type WsServerMessage,
} from "./types";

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
  invalid_session_id: "ID phiên không hợp lệ.",
  invalid_title: "Tiêu đề phiên không hợp lệ (tối đa 200 ký tự).",
  invalid_lifecycle: "Trạng thái tiến độ không hợp lệ.",
  invalid_label_name: "Tên nhãn không hợp lệ (1–32 ký tự).",
  invalid_label_color: "Màu nhãn không hợp lệ.",
  duplicate_label: "Tên nhãn đã tồn tại (không phân biệt hoa/thường).",
  label_not_found: "Không tìm thấy nhãn này (có thể đã bị xóa).",
  too_many_labels: "Mỗi phiên chỉ được gắn tối đa 10 nhãn.",
  unknown_label: "Có nhãn không tồn tại hoặc đã bị xóa. Vui lòng thử lại.",
  invalid_project: "Dự án không hợp lệ hoặc thư mục không tồn tại trên đĩa.",
  session_not_found: "Phiên không còn tồn tại hoặc đã bị xóa.",
  session_active: "Không thể thực hiện khi phiên đang chạy hoặc chờ duyệt.",
  session_has_queue:
    "Không thể đổi dự án khi phiên vẫn còn tin nhắn trong hàng chờ.",
  invalid_group: `Tên nhóm không hợp lệ (1–${MAX_GROUP_NAME_CHARS} ký tự, không chứa ký tự rỗng).`,
  duplicate_group: "Tên nhóm này đã tồn tại trong dự án.",
  group_not_found: "Không tìm thấy nhóm này (có thể đã bị xóa).",
  project_not_found: "Không tìm thấy dự án tương ứng.",
  session_project_mismatch: "Phiên không thuộc cùng dự án với nhóm đã chọn.",
  invalid_session_parent:
    "Không thể gắn phiên cha (chỉ hỗ trợ tối đa 1 cấp và không tự tham chiếu).",
  invalid_branch: "Thông tin mốc rẽ nhánh không hợp lệ.",
  empty_branch_snapshot:
    "Không có tin nhắn nguồn nào tại hoặc trước bước đã chọn để rẽ nhánh.",
  unsupported_agent: "Chỉ hỗ trợ tạo hoặc rẽ nhánh phiên Antigravity.",
  subagent_not_found:
    "Không tìm thấy subagent này hoặc không thuộc phiên đã chọn.",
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
  if (init?.body && !headers.has("Content-Type")) {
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

export function createSession(params: {
  workspacePath?: string;
  prompt: string;
  model?: string;
  agentType?: string;
  parentSessionId?: string;
  groupId?: string;
  branchFromSessionId?: string;
  branchFromStepIndex?: number;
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
  params: { prompt: string; model?: string }
): Promise<AcceptedResponse> {
  return requestJson<AcceptedResponse>(
    `/api/sessions/${encodeURIComponent(sessionId)}/prompt`,
    {
      method: "POST",
      body: JSON.stringify({
        prompt: params.prompt,
        model: params.model && params.model.trim().length > 0 ? params.model.trim() : undefined,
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
