import type { PendingPermissionInfo, Session } from "../types.ts";

export type VoiceEvent =
  | {
      kind: "completed";
      sessionId: string;
      subagentId?: string;
      projectName: string;
      summary: string;
      assistantText?: string;
      dedupeKey: string;
    }
  | {
      kind: "permission";
      sessionId: string;
      subagentId?: string;
      permissionId: string;
      stepIndex: number;
      projectName: string;
      dedupeKey: string;
    }
  | {
      kind: "error";
      sessionId: string;
      subagentId?: string;
      projectName: string;
      summary: string;
      dedupeKey: string;
    };

export interface SeenKeyTracker {
  mark(key: string): boolean;
  clear(): void;
}

export function createSeenKeyTracker(maxSize = 250): SeenKeyTracker {
  const limit = Math.max(1, Math.floor(maxSize));
  const seen = new Set<string>();
  return {
    mark(key: string): boolean {
      if (seen.has(key)) return false;
      seen.add(key);
      while (seen.size > limit) {
        const oldest = seen.values().next().value;
        if (oldest === undefined) break;
        seen.delete(oldest);
      }
      return true;
    },
    clear(): void {
      seen.clear();
    },
  };
}

export interface TurnCompletedInput {
  sessionId: string;
  cancelled: boolean;
  error: string | null;
  assistantText?: string;
  session?: Session | null;
}

export interface VoiceEventTracker {
  seedFromSnapshot(sessions: Session[], permissions: PendingPermissionInfo[]): void;
  onTurnStarted(sessionId: string): void;
  onTurnCompleted(input: TurnCompletedInput): VoiceEvent[];
  onPermissionRequested(perm: PendingPermissionInfo, sessions: Session[]): VoiceEvent[];
  onSnapshotLoaded(
    sessions: Session[],
    permissions: PendingPermissionInfo[],
    sessionErrors?: Record<string, string>
  ): VoiceEvent[];
}

function isActiveStatus(status: string): boolean {
  const norm = status.trim().toLowerCase();
  return norm === "running" || norm === "waiting_permission" || norm === "waiting";
}

function resolvePermissionTarget(
  perm: PendingPermissionInfo,
  sessions: Session[]
): { sessionId: string; subagentId?: string; projectName: string } {
  const parentId = (perm.parentSessionId ?? "").trim();
  const rootId = parentId || perm.sessionId;
  const subagentId = parentId && perm.sessionId !== parentId ? perm.sessionId : undefined;
  const projectName = sessions.find((s) => s.id === rootId)?.projectName ?? "";
  return { sessionId: rootId, subagentId, projectName };
}

export function createVoiceEventTracker(): VoiceEventTracker {
  let initialized = false;
  let realtimeTurnSeq = 0;
  const prevStatuses = new Map<string, string>();
  const prevSubagentStatuses = new Map<string, string>();
  const prevPermissionIds = new Set<string>();
  const realtimeHandledTargets = new Set<string>();
  const realtimeActiveTurnIds = new Set<string>();

  function recordBaseline(sessions: Session[], permissions: PendingPermissionInfo[]): void {
    prevStatuses.clear();
    prevSubagentStatuses.clear();
    for (const s of sessions) {
      prevStatuses.set(s.id, s.status);
      for (const sub of s.subagents ?? []) {
        prevSubagentStatuses.set(`${s.id}:${sub.id}`, sub.status);
      }
    }
    prevPermissionIds.clear();
    for (const p of permissions) {
      prevPermissionIds.add(p.id);
    }
  }

  return {
    seedFromSnapshot(sessions, permissions) {
      recordBaseline(sessions, permissions);
      realtimeHandledTargets.clear();
      realtimeActiveTurnIds.clear();
      initialized = true;
    },

    onTurnStarted(sessionId) {
      const sid = sessionId.trim();
      if (!sid) return;
      realtimeHandledTargets.delete(sid);
      realtimeActiveTurnIds.add(sid);
      prevStatuses.set(sid, "running");
    },

    onTurnCompleted({ sessionId, cancelled, error, assistantText, session }) {
      const sid = sessionId.trim();
      if (!sid) return [];
      realtimeTurnSeq += 1;
      realtimeActiveTurnIds.delete(sid);
      realtimeHandledTargets.add(sid);
      if (cancelled) {
        prevStatuses.set(sid, "idle");
        return [];
      }

      const projectName = session?.projectName ?? "";
      if (error && error.trim()) {
        prevStatuses.set(sid, "error");
        return [
          {
            kind: "error",
            sessionId: sid,
            projectName,
            summary: error.trim(),
            dedupeKey: `error:${sid}:rt:${realtimeTurnSeq}`,
          },
        ];
      }

      prevStatuses.set(sid, "idle");
      return [
        {
          kind: "completed",
          sessionId: sid,
          projectName,
          summary: session?.summary ?? "",
          assistantText: assistantText?.trim() ? assistantText : undefined,
          dedupeKey: `rt-completed:${sid}:${realtimeTurnSeq}`,
        },
      ];
    },

    onPermissionRequested(perm, sessions) {
      prevPermissionIds.add(perm.id);
      const target = resolvePermissionTarget(perm, sessions);
      return [
        {
          kind: "permission",
          sessionId: target.sessionId,
          subagentId: target.subagentId,
          permissionId: perm.id,
          stepIndex: 0,
          projectName: target.projectName,
          dedupeKey: `permission:${perm.id}:0`,
        },
      ];
    },

    onSnapshotLoaded(sessions, permissions, sessionErrors = {}) {
      if (!initialized) {
        recordBaseline(sessions, permissions);
        initialized = true;
        return [];
      }

      const events: VoiceEvent[] = [];
      const currentSessionIds = new Set<string>();
      const currentSubKeys = new Set<string>();

      for (const s of sessions) {
        currentSessionIds.add(s.id);
        const prev = prevStatuses.get(s.id);
        const next = s.status;

        if (realtimeHandledTargets.has(s.id)) {
          if (!isActiveStatus(next)) {
            realtimeHandledTargets.delete(s.id);
            prevStatuses.set(s.id, next);
          } else {
            prevStatuses.set(s.id, next);
          }
        } else if (realtimeActiveTurnIds.has(s.id)) {
          if (isActiveStatus(next)) {
            realtimeActiveTurnIds.delete(s.id);
            prevStatuses.set(s.id, next);
          } else {
            prevStatuses.set(s.id, "running");
          }
        } else {
          if (prev && isActiveStatus(prev) && !isActiveStatus(next)) {
            if (next === "error") {
              const summary = sessionErrors[s.id] ?? s.summary ?? "";
              events.push({
                kind: "error",
                sessionId: s.id,
                projectName: s.projectName,
                summary,
                dedupeKey: `error:${s.id}:${s.updatedAt || summary}`,
              });
            } else if (next === "idle") {
              events.push({
                kind: "completed",
                sessionId: s.id,
                projectName: s.projectName,
                summary: s.summary,
                dedupeKey: `snap-completed:${s.id}:${s.updatedAt}`,
              });
            }
          }
          prevStatuses.set(s.id, next);
        }

        for (const sub of s.subagents ?? []) {
          const subKey = `${s.id}:${sub.id}`;
          currentSubKeys.add(subKey);
          const prevSub = prevSubagentStatuses.get(subKey);
          const nextSub = sub.status.trim().toLowerCase();
          if (prevSub && isActiveStatus(prevSub) && !isActiveStatus(nextSub)) {
            if (nextSub === "error" || nextSub === "failed") {
              events.push({
                kind: "error",
                sessionId: s.id,
                subagentId: sub.id,
                projectName: s.projectName,
                summary: sub.name || s.summary,
                dedupeKey: `error:${subKey}:${sub.updatedAt ?? ""}`,
              });
            } else if (nextSub === "completed" || nextSub === "idle" || nextSub === "done") {
              events.push({
                kind: "completed",
                sessionId: s.id,
                subagentId: sub.id,
                projectName: s.projectName,
                summary: sub.name || s.summary,
                dedupeKey: `snap-completed:${subKey}:${sub.updatedAt ?? ""}`,
              });
            }
          }
          prevSubagentStatuses.set(subKey, nextSub);
        }
      }

      for (const sid of Array.from(prevStatuses.keys())) {
        if (!currentSessionIds.has(sid)) {
          prevStatuses.delete(sid);
          realtimeHandledTargets.delete(sid);
          realtimeActiveTurnIds.delete(sid);
        }
      }
      for (const key of Array.from(prevSubagentStatuses.keys())) {
        if (!currentSubKeys.has(key)) {
          prevSubagentStatuses.delete(key);
        }
      }

      const currentPermIds = new Set<string>();
      for (const p of permissions) {
        currentPermIds.add(p.id);
        if (!prevPermissionIds.has(p.id)) {
          const target = resolvePermissionTarget(p, sessions);
          events.push({
            kind: "permission",
            sessionId: target.sessionId,
            subagentId: target.subagentId,
            permissionId: p.id,
            stepIndex: 0,
            projectName: target.projectName,
            dedupeKey: `permission:${p.id}:0`,
          });
        }
      }
      prevPermissionIds.clear();
      for (const id of currentPermIds) {
        prevPermissionIds.add(id);
      }

      return events;
    },
  };
}
