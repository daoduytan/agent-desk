import {
  hasActiveSubagent,
  isSubagentActive,
  type PendingPermissionInfo,
  type Session,
  type SessionStatus,
  type SubagentInfo,
} from "../types.ts";

export const SUBAGENT_POLL_INTERVAL_MS = 3500;

export interface ParsedHashRoute {
  sessionId: string | null;
  subagentId: string | null;
}

function decodeRouteSegment(raw: string | undefined): string | null {
  if (!raw) return null;
  let decoded = raw;
  try {
    decoded = decodeURIComponent(raw);
  } catch {
    decoded = raw;
  }
  const trimmed = decoded.trim();
  return trimmed.length > 0 ? trimmed : null;
}

export function parseRouteFromHash(hash: string): ParsedHashRoute {
  const cleaned = hash.replace(/^#/, "");
  const match = /^\/session\/([^/?#]+)(?:\/subagent\/([^/?#]+))?/.exec(cleaned);
  if (!match) return { sessionId: null, subagentId: null };
  const sessionId = decodeRouteSegment(match[1]);
  if (!sessionId) return { sessionId: null, subagentId: null };
  const subagentId = decodeRouteSegment(match[2]);
  return { sessionId, subagentId };
}

export function hashForSession(sessionId: string): string {
  return `#/session/${encodeURIComponent(sessionId)}`;
}

export function hashForSubagent(
  parentSessionId: string,
  subagentId: string
): string {
  return `#/session/${encodeURIComponent(parentSessionId)}/subagent/${encodeURIComponent(subagentId)}`;
}

export function shouldPollForSubagents(params: {
  authenticated: boolean;
  isVisible: boolean;
  activeSubagentId: string | null;
  sessions: readonly Pick<Session, "subagents" | "waitingSubagents">[];
}): boolean {
  if (!params.authenticated || !params.isVisible) {
    return false;
  }
  if (params.activeSubagentId !== null) {
    return true;
  }
  return params.sessions.some(
    (sess) => Boolean(sess.waitingSubagents) || hasActiveSubagent(sess)
  );
}

export function truncateCharsPrefix(raw: string, maxChars: number): string {
  return Array.from(raw).slice(0, maxChars).join("");
}

export function subagentDisplayName(
  subagentId: string,
  sub?: Pick<SubagentInfo, "name"> | null
): string {
  const name = sub?.name.trim() ?? "";
  if (name.length > 0) return name;
  const prefix = truncateCharsPrefix(subagentId.trim(), 8);
  return prefix.length > 0 ? `Subagent #${prefix}` : "Subagent";
}

export function subagentStatusLabel(
  sub?: Pick<SubagentInfo, "status" | "hasPendingPermission"> | null
): string {
  if (!sub) return "Rảnh";
  if (sub.hasPendingPermission || sub.status === "waiting_permission") {
    return "Cần duyệt";
  }
  switch (sub.status) {
    case "running":
      return "Đang chạy";
    case "error":
      return "Lỗi";
    case "idle":
    default:
      return "Rảnh";
  }
}

export function effectiveSubagentStatus(
  sub?: Pick<SubagentInfo, "status" | "hasPendingPermission"> | null
): SessionStatus {
  if (!sub) return "idle";
  if (sub.hasPendingPermission || sub.status === "waiting_permission") {
    return "waiting_permission";
  }
  return sub.status;
}

export interface InboxSubagentsSummary {
  line: string;
  hasWaitingPermission: boolean;
}

export function formatActiveSubagentsSummary(
  subagents?: readonly SubagentInfo[]
): InboxSubagentsSummary | null {
  if (!subagents || subagents.length === 0) return null;
  const active = subagents.filter((sub) => isSubagentActive(sub));
  if (active.length === 0) return null;

  const hasWaitingPermission = active.some(
    (sub) =>
      Boolean(sub.hasPendingPermission) || sub.status === "waiting_permission"
  );
  const names = active.slice(0, 2).map((sub) => {
    const trimmed = sub.name.trim();
    if (trimmed.length > 0) return trimmed;
    const prefix = truncateCharsPrefix(sub.id.trim(), 8);
    return prefix.length > 0 ? `#${prefix}` : "Subagent";
  });
  const extra = Math.max(0, active.length - 2);
  const line =
    extra > 0
      ? `Subagent: ${names.join(", ")} (+${extra})`
      : `Subagent: ${names.join(", ")}`;

  return { line, hasWaitingPermission };
}

export function permissionSubagentBadgeLabel(
  perm: Pick<
    PendingPermissionInfo,
    "sessionId" | "parentSessionId" | "subagentName"
  >
): string | null {
  const hasParent = (perm.parentSessionId?.trim().length ?? 0) > 0;
  const trimmedName = perm.subagentName?.trim() ?? "";
  if (!hasParent && trimmedName.length === 0) {
    return null;
  }
  if (trimmedName.length > 0) {
    return `Subagent: ${trimmedName}`;
  }
  const prefix = truncateCharsPrefix(perm.sessionId.trim(), 8);
  return prefix.length > 0 ? `Subagent: #${prefix}` : "Subagent";
}

export function permissionViewSubagentTarget(
  perm: Pick<PendingPermissionInfo, "sessionId" | "parentSessionId">,
  currentSubagentId?: string | null
): { parentSessionId: string; subagentId: string } | null {
  const parentSessionId = perm.parentSessionId?.trim() ?? "";
  const subagentId = perm.sessionId.trim();
  if (!parentSessionId || !subagentId) {
    return null;
  }
  if (currentSubagentId && currentSubagentId.trim() === subagentId) {
    return null;
  }
  return { parentSessionId, subagentId };
}
