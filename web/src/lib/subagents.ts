import {
  hasActiveSubagent,
  isSubagentActive,
  permissionBelongsToSession,
  type ChatMessage,
  type PendingPermissionInfo,
  type ServerStreamingTurn,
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
  if (!sub) return "Idle";
  if (sub.hasPendingPermission || sub.status === "waiting_permission") {
    return "Needs approval";
  }
  switch (sub.status) {
    case "running":
      return "Running";
    case "error":
      return "Error";
    case "idle":
    default:
      return "Idle";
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

export function reconcileSessionsOnPermissionResolved(
  sessions: readonly Session[],
  remainingPermissions: readonly PendingPermissionInfo[],
  streamingTurns: Readonly<Record<string, ServerStreamingTurn>>,
  permId: string,
  sessionId: string,
  resolvedPerm: PendingPermissionInfo | undefined,
  nowMs: number
): { sessions: Session[]; isSubagentPermission: boolean } {
  const isSubagentPermission =
    Boolean(resolvedPerm?.parentSessionId?.trim()) ||
    sessions.some(
      (s) =>
        s.id !== sessionId &&
        Boolean(s.subagents?.some((sub) => sub.id === sessionId))
    );

  const nextSessions = sessions.map((s) => {
    const matchesSession = resolvedPerm
      ? permissionBelongsToSession(resolvedPerm, s.id)
      : s.id === sessionId ||
        Boolean(s.subagents?.some((sub) => sub.id === sessionId));
    if (!matchesSession) return s;

    const hasOtherPermForSession = remainingPermissions.some(
      (p) => p.id !== permId && permissionBelongsToSession(p, s.id)
    );
    const nextSubagents = s.subagents?.map((sub) => {
      if (sub.id !== sessionId) return sub;
      const subStillHasPerm = remainingPermissions.some(
        (p) => p.id !== permId && p.sessionId === sub.id
      );
      if (subStillHasPerm) return sub;
      return {
        ...sub,
        hasPendingPermission: false,
        status:
          sub.status === "waiting_permission"
            ? ("idle" as const)
            : sub.status,
        updatedAt: nowMs,
      };
    });
    const stillHasWaitingSub = Boolean(
      nextSubagents?.some(
        (sub) =>
          Boolean(sub.hasPendingPermission) ||
          sub.status === "waiting_permission"
      )
    );
    const stillHasActiveSub = Boolean(
      nextSubagents?.some((sub) => isSubagentActive(sub))
    );
    const nextStatus =
      s.status === "waiting_permission" &&
      !hasOtherPermForSession &&
      !stillHasWaitingSub
        ? streamingTurns[s.id] || stillHasActiveSub
          ? ("running" as const)
          : ("idle" as const)
        : s.status;
    const nextWaitingSubagents =
      s.waitingSubagents && !stillHasActiveSub && !hasOtherPermForSession
        ? false
        : s.waitingSubagents;

    return {
      ...s,
      status: nextStatus,
      waitingSubagents: nextWaitingSubagents,
      subagents: nextSubagents,
      updatedAt: nowMs,
    };
  });

  return { sessions: nextSessions, isSubagentPermission };
}

export interface SubagentScrollSnapshot {
  sig: string;
  permCount: number;
}

export function computeLastMessageSignature(
  messages: readonly ChatMessage[]
): string {
  const last = messages[messages.length - 1];
  if (!last) return "empty";
  return `${last.id}:${last.stepIndex}:${last.content.length}:${last.thinking.length}:${last.toolArgs.length}`;
}

export function shouldAutoScrollSubagentDetail(
  prev: SubagentScrollSnapshot,
  next: SubagentScrollSnapshot
): boolean {
  return (
    (next.sig !== prev.sig && next.sig !== "empty") ||
    next.permCount > prev.permCount
  );
}
