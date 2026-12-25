import { useEffect, useMemo, useState } from "react";
import { setSessionLifecycle } from "../api";
import { matchesSearchQuery } from "../lib/search";
import {
  isRecentlyFinishedSession,
  stripMarkdownPreview,
} from "../lib/notifications";
import { CodingAgentIcon } from "./CodingAgentIcon";
import { StatusSpinner } from "./StatusSpinner";
import { formatActiveSubagentsSummary } from "../lib/subagents";
import {
  countActiveWorkflowRuns,
  getActiveWorkflowForSession,
  workflowRunProgressLabel,
  workflowRunStatusLabel,
} from "../lib/workflows";
import {
  effectivePermissionSessionId,
  getLabelColorClass,
  getLifecycleLabel,
  groupsForProjectName,
  hasActiveSubagent,
  isSessionPinned,
  resolveRootSession,
  resolveSessionLabels,
  SESSION_LIFECYCLE_ORDER,
  sessionDisplayTitle,
  sessionMatchesGroup,
  type AgentType,
  type PendingPermissionInfo,
  type Project,
  type ServerStreamingTurn,
  type Session,
  type SessionGroup,
  type SessionLabel,
  type SessionLifecycleState,
  type SessionStatus,
  type WorkflowRun,
  type WsConnectionStatus,
} from "../types";

type QuickFilter = "all" | "attention" | "running" | "finished";

interface InboxThread {
  root: Session;
  children: Session[];
  maxPermCount: number;
  maxStatusRank: number;
  latestPinnedAt: number | null;
  latestUpdatedAt: number;
}

interface SessionInboxProps {
  appName: string;
  wsStatus: WsConnectionStatus;
  sessions: Session[];
  projects: Project[];
  labels: SessionLabel[];
  groups: SessionGroup[];
  pendingPermissions: PendingPermissionInfo[];
  streamingTurns: Record<string, ServerStreamingTurn>;
  workflowRuns: WorkflowRun[];
  unreadCompletedIds?: ReadonlySet<string>;
  loading: boolean;
  error: string | null;
  onDismissError: () => void;
  onRefresh: () => void;
  onSelectSession: (sessionId: string) => void;
  onOpenNewSession: (preset?: {
    workspacePath?: string;
    groupId?: string;
  }) => void;
  activeCloneCount: number;
  openPrCount: number;
  extensionsCount: number;
  activeFeatureCount?: number;
  waitingFeatureConfirmCount?: number;
  onOpenProjects: () => void;
  onOpenPullRequests: () => void;
  onOpenExtensions: () => void;
  onOpenWorkflows: () => void;
  onOpenFeatures?: () => void;
  onOpenSettings: () => void;
}

function wsLabel(status: WsConnectionStatus): string {
  switch (status) {
    case "connected":
      return "Đã kết nối";
    case "reconnecting":
      return "Đang kết nối lại...";
    case "connecting":
      return "Đang kết nối...";
    case "disconnected":
      return "Mất kết nối";
  }
}

function agentDisplayName(agent: AgentType): string {
  switch (agent) {
    case "antigravity":
      return "Antigravity";
    case "opencode":
      return "OpenCode";
    case "codex":
      return "Codex";
    case "cline":
      return "Cline";
    case "cursor":
      return "Grok Build";
    case "devin":
      return "Devin";
    default:
      return String(agent);
  }
}

function formatRelativeTime(epochMs: number): string {
  if (!epochMs || epochMs <= 0) return "";
  const diffSec = Math.max(0, Math.floor((Date.now() - epochMs) / 1000));
  if (diffSec < 60) return "vừa xong";
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) return `${diffMin} phút trước`;
  const diffHr = Math.floor(diffMin / 60);
  if (diffHr < 24) return `${diffHr} giờ trước`;
  const diffDay = Math.floor(diffHr / 24);
  if (diffDay < 30) return `${diffDay} ngày trước`;
  return new Date(epochMs).toLocaleDateString("vi-VN");
}

function effectiveStatus(
  session: Session,
  permCount: number,
  hasStreamingTurn: boolean
): SessionStatus {
  if (
    permCount > 0 ||
    session.subagents?.some(
      (sub) =>
        sub.status === "waiting_permission" || Boolean(sub.hasPendingPermission)
    )
  ) {
    return "waiting_permission";
  }
  if (hasStreamingTurn || hasActiveSubagent(session)) {
    return "running";
  }
  return session.status;
}

function statusPriorityRank(status: SessionStatus): number {
  switch (status) {
    case "waiting_permission":
      return 3;
    case "running":
      return 2;
    case "error":
      return 1;
    default:
      return 0;
  }
}

export function SessionInbox({
  appName,
  wsStatus,
  sessions,
  projects,
  labels,
  groups,
  pendingPermissions,
  streamingTurns,
  workflowRuns,
  unreadCompletedIds,
  loading,
  error,
  onDismissError,
  onRefresh,
  onSelectSession,
  onOpenNewSession,
  activeCloneCount,
  openPrCount,
  extensionsCount,
  activeFeatureCount = 0,
  waitingFeatureConfirmCount = 0,
  onOpenProjects,
  onOpenPullRequests,
  onOpenExtensions,
  onOpenWorkflows,
  onOpenFeatures,
  onOpenSettings,
}: SessionInboxProps) {
  const [search, setSearch] = useState("");
  const [quickFilter, setQuickFilter] = useState<QuickFilter>("all");
  const [selectedProject, setSelectedProject] = useState<string>("all");
  const [selectedGroupId, setSelectedGroupId] = useState<string>("all");
  const [selectedLifecycle, setSelectedLifecycle] = useState<
    "all" | SessionLifecycleState
  >("all");
  const [selectedLabelId, setSelectedLabelId] = useState<string>("all");
  const [filtersOpen, setFiltersOpen] = useState(false);
  const [collapsedParentIds, setCollapsedParentIds] = useState<Set<string>>(
    () => new Set()
  );
  const [finishedClockMs, setFinishedClockMs] = useState(() => Date.now());
  const [lifecyclePopover, setLifecyclePopover] = useState<{
    sessionId: string;
    mode: "picker" | "menu";
  } | null>(null);
  const [lifecycleBusyId, setLifecycleBusyId] = useState<string | null>(null);

  useEffect(() => {
    const id = window.setInterval(() => setFinishedClockMs(Date.now()), 60_000);
    return () => window.clearInterval(id);
  }, []);

  useEffect(() => {
    if (!lifecyclePopover) return;
    const handleOutside = (e: MouseEvent) => {
      const target = e.target as HTMLElement | null;
      if (target?.closest(".session-lifecycle-popover-wrap")) return;
      setLifecyclePopover(null);
    };
    const handleKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setLifecyclePopover(null);
      }
    };
    document.addEventListener("mousedown", handleOutside);
    document.addEventListener("keydown", handleKey);
    return () => {
      document.removeEventListener("mousedown", handleOutside);
      document.removeEventListener("keydown", handleKey);
    };
  }, [lifecyclePopover]);

  const handleSelectSessionLifecycle = async (
    sessionId: string,
    currentState: SessionLifecycleState | null,
    nextState: SessionLifecycleState | ""
  ) => {
    setLifecyclePopover(null);
    const normalized = nextState === "" ? null : nextState;
    if (normalized === currentState) return;
    setLifecycleBusyId(sessionId);
    try {
      await setSessionLifecycle(sessionId, nextState);
      onRefresh();
    } finally {
      setLifecycleBusyId(null);
    }
  };

  const lifecycleGlyph = (state: SessionLifecycleState): string => {
    switch (state) {
      case "active":
        return "◉";
      case "on_hold":
        return "⏸";
      case "complete":
        return "✓";
      case "dropped":
        return "✕";
    }
  };

  const activeSecondaryFilterCount =
    (selectedLifecycle !== "all" ? 1 : 0) +
    (selectedLabelId !== "all" ? 1 : 0) +
    (selectedProject !== "all" ? 1 : 0) +
    (selectedGroupId !== "all" ? 1 : 0);

  const labelsById = useMemo(() => {
    const map = new Map<string, SessionLabel>();
    for (const label of labels) {
      if (label.id) map.set(label.id, label);
    }
    return map;
  }, [labels]);

  const groupsById = useMemo(() => {
    const map = new Map<string, SessionGroup>();
    for (const grp of groups) {
      if (grp.id) map.set(grp.id, grp);
    }
    return map;
  }, [groups]);

  const sessionsById = useMemo(() => {
    const map = new Map<string, Session>();
    for (const sess of sessions) {
      if (sess.id) map.set(sess.id, sess);
    }
    return map;
  }, [sessions]);

  const activeWorkflowCount = useMemo(
    () => countActiveWorkflowRuns(workflowRuns),
    [workflowRuns]
  );
  const waitingCheckpointCount = useMemo(
    () => workflowRuns.filter((r) => r.status === "waiting_checkpoint").length,
    [workflowRuns]
  );

  const selectedProjectGroups = useMemo(() => {
    if (selectedProject === "all") return [];
    return groupsForProjectName(groups, projects, selectedProject);
  }, [groups, projects, selectedProject]);

  useEffect(() => {
    if (selectedLabelId !== "all" && !labelsById.has(selectedLabelId)) {
      setSelectedLabelId("all");
    }
  }, [selectedLabelId, labelsById]);

  useEffect(() => {
    if (selectedProject === "all") {
      if (selectedGroupId !== "all") {
        setSelectedGroupId("all");
      }
      return;
    }
    if (
      selectedGroupId !== "all" &&
      !selectedProjectGroups.some((g) => g.id === selectedGroupId)
    ) {
      setSelectedGroupId("all");
    }
  }, [selectedProject, selectedGroupId, selectedProjectGroups]);

  const permsBySession = useMemo(() => {
    const map = new Map<string, PendingPermissionInfo[]>();
    for (const perm of pendingPermissions) {
      const targetId = effectivePermissionSessionId(perm);
      const list = map.get(targetId) ?? [];
      list.push(perm);
      map.set(targetId, list);
    }
    return map;
  }, [pendingPermissions]);

  const projectNames = useMemo(() => {
    const set = new Set<string>();
    for (const proj of projects) {
      if (proj.name.trim()) set.add(proj.name.trim());
    }
    for (const sess of sessions) {
      if (sess.projectName.trim()) set.add(sess.projectName.trim());
    }
    return Array.from(set).sort((a, b) => a.localeCompare(b));
  }, [projects, sessions]);

  const counts = useMemo(() => {
    let attention = 0;
    let running = 0;
    let finished = 0;
    const lifecycle: Record<SessionLifecycleState, number> = {
      active: 0,
      on_hold: 0,
      complete: 0,
      dropped: 0,
    };
    for (const sess of sessions) {
      const st = effectiveStatus(
        sess,
        permsBySession.get(sess.id)?.length ?? 0,
        Boolean(streamingTurns[sess.id])
      );
      if (st === "waiting_permission") attention += 1;
      if (st === "running") running += 1;
      if (
        st === "idle" &&
        isRecentlyFinishedSession(sess, finishedClockMs, unreadCompletedIds)
      ) {
        finished += 1;
      }
      const lc = sess.lifecycleState;
      if (lc && lc in lifecycle) {
        lifecycle[lc] += 1;
      }
    }
    return { attention, running, finished, lifecycle };
  }, [
    sessions,
    permsBySession,
    streamingTurns,
    finishedClockMs,
    unreadCompletedIds,
  ]);

  const visibleSessions = useMemo(() => {
    const filtered = sessions.filter((sess) => {
      const permCount = permsBySession.get(sess.id)?.length ?? 0;
      const st = effectiveStatus(
        sess,
        permCount,
        Boolean(streamingTurns[sess.id])
      );

      if (quickFilter === "attention" && st !== "waiting_permission") {
        return false;
      }
      if (quickFilter === "running" && st !== "running") {
        return false;
      }
      if (
        quickFilter === "finished" &&
        (st !== "idle" ||
          !isRecentlyFinishedSession(sess, finishedClockMs, unreadCompletedIds))
      ) {
        return false;
      }
      if (selectedProject !== "all" && sess.projectName !== selectedProject) {
        return false;
      }
      if (
        selectedGroupId !== "all" &&
        !sessionMatchesGroup(sess, selectedGroupId, sessionsById)
      ) {
        return false;
      }
      if (
        selectedLifecycle !== "all" &&
        sess.lifecycleState !== selectedLifecycle
      ) {
        return false;
      }
      if (
        selectedLabelId !== "all" &&
        !sess.labelIds.includes(selectedLabelId)
      ) {
        return false;
      }
      if (search.trim().length > 0) {
        const labelNames = resolveSessionLabels(sess.labelIds, labelsById).map(
          (l) => l.name
        );
        const rootSess = resolveRootSession(sessionsById, sess);
        const effectiveGroupId =
          sess.groupId.trim() || rootSess.groupId.trim();
        const groupName = effectiveGroupId
          ? groupsById.get(effectiveGroupId)?.name
          : undefined;
        const subagentTerms =
          sess.subagents?.flatMap((sub) => [sub.name, sub.role ?? ""]) ?? [];
        const matches = matchesSearchQuery(search, [
          sess.title,
          sess.projectName,
          sess.workspacePath,
          sess.summary,
          sess.id,
          ...labelNames,
          ...subagentTerms,
          ...(groupName ? [groupName] : []),
        ]);
        if (!matches) return false;
      }
      return true;
    });

    return filtered;
  }, [
    sessions,
    sessionsById,
    permsBySession,
    streamingTurns,
    quickFilter,
    selectedProject,
    selectedGroupId,
    selectedLifecycle,
    selectedLabelId,
    search,
    labelsById,
    groupsById,
    finishedClockMs,
    unreadCompletedIds,
  ]);

  const {
    pinnedThreads,
    unpinnedThreads,
    pinnedSessionCount,
    unpinnedSessionCount,
  } = useMemo(() => {
    const compareSessions = (a: Session, b: Session): number => {
      const aPerm = permsBySession.get(a.id)?.length ?? 0;
      const bPerm = permsBySession.get(b.id)?.length ?? 0;
      if (aPerm !== bPerm) return bPerm - aPerm;

      const aRank = statusPriorityRank(
        effectiveStatus(a, aPerm, Boolean(streamingTurns[a.id]))
      );
      const bRank = statusPriorityRank(
        effectiveStatus(b, bPerm, Boolean(streamingTurns[b.id]))
      );
      if (aRank !== bRank) return bRank - aRank;

      const aPinned = a.pinnedAt ?? 0;
      const bPinned = b.pinnedAt ?? 0;
      if (aPinned !== bPinned) return bPinned - aPinned;

      if (a.updatedAt !== b.updatedAt) return b.updatedAt - a.updatedAt;
      return a.id.localeCompare(b.id);
    };

    const filteredById = new Map<string, Session>();
    for (const sess of visibleSessions) {
      filteredById.set(sess.id, sess);
    }

    const isAttachedChild = (sess: Session): boolean => {
      const pid = sess.parentSessionId.trim();
      if (!pid || pid === sess.id) return false;
      const parent = filteredById.get(pid);
      if (!parent) return false;
      const gp = parent.parentSessionId.trim();
      return !gp || gp === parent.id || !filteredById.has(gp);
    };

    const childrenByParent = new Map<string, Session[]>();
    const roots: Session[] = [];
    for (const sess of visibleSessions) {
      if (isAttachedChild(sess)) {
        const pid = sess.parentSessionId.trim();
        const list = childrenByParent.get(pid) ?? [];
        list.push(sess);
        childrenByParent.set(pid, list);
      } else {
        roots.push(sess);
      }
    }

    const pinned: InboxThread[] = [];
    const unpinned: InboxThread[] = [];

    for (const root of roots) {
      const children = [...(childrenByParent.get(root.id) ?? [])].sort(
        compareSessions
      );

      let maxPermCount = permsBySession.get(root.id)?.length ?? 0;
      let maxStatusRank = statusPriorityRank(
        effectiveStatus(root, maxPermCount, Boolean(streamingTurns[root.id]))
      );
      let latestPinnedAt: number | null = isSessionPinned(root)
        ? (root.pinnedAt ?? 0)
        : null;
      let latestUpdatedAt = root.updatedAt;

      for (const child of children) {
        const childPerm = permsBySession.get(child.id)?.length ?? 0;
        const childRank = statusPriorityRank(
          effectiveStatus(child, childPerm, Boolean(streamingTurns[child.id]))
        );
        if (childPerm > maxPermCount) maxPermCount = childPerm;
        if (childRank > maxStatusRank) maxStatusRank = childRank;
        if (isSessionPinned(child)) {
          const childPin = child.pinnedAt ?? 0;
          latestPinnedAt =
            latestPinnedAt === null
              ? childPin
              : Math.max(latestPinnedAt, childPin);
        }
        if (child.updatedAt > latestUpdatedAt) {
          latestUpdatedAt = child.updatedAt;
        }
      }

      const thread: InboxThread = {
        root,
        children,
        maxPermCount,
        maxStatusRank,
        latestPinnedAt,
        latestUpdatedAt,
      };
      if (latestPinnedAt !== null) {
        pinned.push(thread);
      } else {
        unpinned.push(thread);
      }
    }

    const compareThreads = (a: InboxThread, b: InboxThread): number => {
      if (a.maxPermCount !== b.maxPermCount) {
        return b.maxPermCount - a.maxPermCount;
      }
      if (a.maxStatusRank !== b.maxStatusRank) {
        return b.maxStatusRank - a.maxStatusRank;
      }
      const aPin = a.latestPinnedAt ?? 0;
      const bPin = b.latestPinnedAt ?? 0;
      if (aPin !== bPin) return bPin - aPin;
      if (a.latestUpdatedAt !== b.latestUpdatedAt) {
        return b.latestUpdatedAt - a.latestUpdatedAt;
      }
      return a.root.id.localeCompare(b.root.id);
    };

    pinned.sort(compareThreads);
    unpinned.sort(compareThreads);

    const pinnedCount = pinned.reduce(
      (acc, t) => acc + 1 + t.children.length,
      0
    );
    const unpinnedCount = unpinned.reduce(
      (acc, t) => acc + 1 + t.children.length,
      0
    );

    return {
      pinnedThreads: pinned,
      unpinnedThreads: unpinned,
      pinnedSessionCount: pinnedCount,
      unpinnedSessionCount: unpinnedCount,
    };
  }, [visibleSessions, permsBySession, streamingTurns]);

  const toggleParentCollapsed = (parentId: string) => {
    setCollapsedParentIds((prev) => {
      const next = new Set(prev);
      if (next.has(parentId)) {
        next.delete(parentId);
      } else {
        next.add(parentId);
      }
      return next;
    });
  };

  const clearAllFilters = () => {
    setSearch("");
    setQuickFilter("all");
    setSelectedProject("all");
    setSelectedGroupId("all");
    setSelectedLifecycle("all");
    setSelectedLabelId("all");
  };

  const handleOpenCreateSession = () => {
    if (selectedProject !== "all") {
      const selectedGroup =
        selectedGroupId !== "all" ? groupsById.get(selectedGroupId) : undefined;
      const matchedProj =
        (selectedGroup
          ? projects.find((p) => p.id === selectedGroup.projectId)
          : undefined) ??
        projects.find((p) => p.name.trim() === selectedProject);
      const fallbackWs = sessions.find(
        (s) => s.projectName === selectedProject && s.workspacePath.trim()
      )?.workspacePath;
      onOpenNewSession({
        workspacePath: matchedProj?.path || fallbackWs || undefined,
        groupId: selectedGroup?.id,
      });
      return;
    }
    onOpenNewSession();
  };

  const renderSessionCard = (
    session: Session,
    opts: { isChild: boolean; childCount: number; childrenCollapsed: boolean }
  ) => {
    const perms = permsBySession.get(session.id) ?? [];
    const st = effectiveStatus(
      session,
      perms.length,
      Boolean(streamingTurns[session.id])
    );
    const title = sessionDisplayTitle(session);
    const pinned = isSessionPinned(session);
    const sessionLabels = resolveSessionLabels(session.labelIds, labelsById);
    const visibleLabels = sessionLabels.slice(0, 3);
    const overflowCount = Math.max(0, sessionLabels.length - visibleLabels.length);
    const isDropped = session.lifecycleState === "dropped";
    const groupName =
      !opts.isChild && session.groupId.trim().length > 0
        ? groupsById.get(session.groupId.trim())?.name
        : undefined;
    const isBranch = Boolean(session.branchOrigin);
    const isSubOrPromotedChild =
      opts.isChild || session.parentSessionId.trim().length > 0;
    const isWaitingSubagent =
      st === "running" && Boolean(session.waitingSubagents);
    const activeSubagentsSummary = formatActiveSubagentsSummary(
      session.subagents
    );
    const activeWorkflow = getActiveWorkflowForSession(
      workflowRuns,
      session.id
    );
    const firstPermSubagent = perms[0]?.subagentName?.trim() ?? "";
    const isUnreadCompleted = Boolean(unreadCompletedIds?.has(session.id));
    const isRecentlyDone =
      st === "idle" &&
      isRecentlyFinishedSession(session, finishedClockMs, unreadCompletedIds);
    const cleanedSummary = stripMarkdownPreview(session.summary, 140);
    const showSummary =
      cleanedSummary.length > 0 &&
      cleanedSummary.toLowerCase() !== title.trim().toLowerCase();

    return (
      <div
        key={session.id}
        className={`session-card ${
          perms.length > 0 || st === "waiting_permission"
            ? "session-card--permission"
            : st === "error"
              ? "session-card--error"
              : isUnreadCompleted
                ? "session-card--completed"
                : ""
        } ${isDropped ? "session-card--dropped" : ""} ${
          opts.isChild ? "session-card--child" : ""
        }`}
        onClick={(e) => {
          if ((e.target as HTMLElement).closest("button")) return;
          onSelectSession(session.id);
        }}
      >
        <div className="session-card-top">
          <div className="session-card-title-row">
            {!opts.isChild && session.lifecycleState ? (
              <div className="session-lifecycle-popover-wrap">
                <button
                  type="button"
                  className={`session-lc-icon-btn session-lc-icon-btn--${session.lifecycleState}`}
                  aria-label={`Trạng thái phiên: ${getLifecycleLabel(session.lifecycleState)}`}
                  title={`Trạng thái: ${getLifecycleLabel(session.lifecycleState)} — Nhấn để đổi`}
                  disabled={lifecycleBusyId === session.id}
                  onClick={(e) => {
                    e.stopPropagation();
                    setLifecyclePopover((prev) =>
                      prev?.sessionId === session.id && prev.mode === "picker"
                        ? null
                        : { sessionId: session.id, mode: "picker" }
                    );
                  }}
                >
                  <span aria-hidden="true">
                    {lifecycleGlyph(session.lifecycleState)}
                  </span>
                </button>
                {lifecyclePopover?.sessionId === session.id &&
                  lifecyclePopover.mode === "picker" && (
                    <div
                      className="session-lc-popover"
                      role="menu"
                      aria-label="Chọn trạng thái phiên"
                      onClick={(e) => e.stopPropagation()}
                    >
                      {SESSION_LIFECYCLE_ORDER.map((lc) => {
                        const active = session.lifecycleState === lc;
                        return (
                          <button
                            key={lc}
                            type="button"
                            role="menuitemradio"
                            aria-checked={active}
                            className={`session-lc-option session-lc-option--${lc} ${
                              active ? "is-selected" : ""
                            }`}
                            onClick={() =>
                              void handleSelectSessionLifecycle(
                                session.id,
                                session.lifecycleState,
                                lc
                              )
                            }
                          >
                            <span className="session-lc-option-glyph" aria-hidden="true">
                              {lifecycleGlyph(lc)}
                            </span>
                            <span>{getLifecycleLabel(lc)}</span>
                            {active && (
                              <span className="session-lc-option-check" aria-hidden="true">
                                ✓
                              </span>
                            )}
                          </button>
                        );
                      })}
                      <div className="session-lc-divider" />
                      <button
                        type="button"
                        role="menuitem"
                        className="session-lc-option session-lc-option--clear"
                        onClick={() =>
                          void handleSelectSessionLifecycle(
                            session.id,
                            session.lifecycleState,
                            ""
                          )
                        }
                      >
                        <span className="session-lc-option-glyph" aria-hidden="true">
                          ×
                        </span>
                        <span>Bỏ trạng thái (None)</span>
                      </button>
                    </div>
                  )}
              </div>
            ) : opts.isChild && session.lifecycleState ? (
              <span
                className={`session-lc-static-icon session-lc-icon-btn--${session.lifecycleState}`}
                title={`Trạng thái: ${getLifecycleLabel(session.lifecycleState)}`}
                aria-label={`Trạng thái: ${getLifecycleLabel(session.lifecycleState)}`}
              >
                {lifecycleGlyph(session.lifecycleState)}
              </span>
            ) : null}
            <button
              type="button"
              className="session-card-title-btn"
              onClick={() => onSelectSession(session.id)}
            >
              <h2 className="session-card-title">{title}</h2>
            </button>
          </div>

          <div className="session-card-top-right">
            {!opts.isChild && opts.childCount > 0 && (
              <button
                type="button"
                className="thread-collapse-btn"
                aria-expanded={!opts.childrenCollapsed}
                aria-label={
                  opts.childrenCollapsed
                    ? `Mở rộng ${opts.childCount} phiên con`
                    : `Thu gọn ${opts.childCount} phiên con`
                }
                onClick={() => toggleParentCollapsed(session.id)}
              >
                <span className="thread-collapse-pill">
                  {opts.childrenCollapsed ? "▸" : "▾"} {opts.childCount}
                </span>
              </button>
            )}
            {isRecentlyDone && (
              <span
                className={`session-done-badge ${
                  isUnreadCompleted ? "session-done-badge--unread" : ""
                }`}
              >
                <span className="session-done-dot" aria-hidden="true" />
                Vừa xong
              </span>
            )}
            {!opts.isChild && (
              <div className="session-lifecycle-popover-wrap">
                <button
                  type="button"
                  className="session-card-menu-btn"
                  aria-label={`Tác vụ cho ${title}`}
                  aria-haspopup="menu"
                  aria-expanded={
                    lifecyclePopover?.sessionId === session.id &&
                    lifecyclePopover.mode === "menu"
                  }
                  title="Tác vụ phiên"
                  onClick={(e) => {
                    e.stopPropagation();
                    setLifecyclePopover((prev) =>
                      prev?.sessionId === session.id && prev.mode === "menu"
                        ? null
                        : { sessionId: session.id, mode: "menu" }
                    );
                  }}
                >
                  ⋯
                </button>
                {lifecyclePopover?.sessionId === session.id &&
                  lifecyclePopover.mode === "menu" && (
                    <div
                      className="session-lc-popover session-lc-popover--right"
                      role="menu"
                      aria-label="Trạng thái phiên"
                      onClick={(e) => e.stopPropagation()}
                    >
                      <div className="session-lc-popover-heading">Trạng thái</div>
                      {SESSION_LIFECYCLE_ORDER.map((lc) => {
                        const active = session.lifecycleState === lc;
                        return (
                          <button
                            key={lc}
                            type="button"
                            role="menuitemradio"
                            aria-checked={active}
                            className={`session-lc-option session-lc-option--${lc} ${
                              active ? "is-selected" : ""
                            }`}
                            onClick={() =>
                              void handleSelectSessionLifecycle(
                                session.id,
                                session.lifecycleState,
                                lc
                              )
                            }
                          >
                            <span className="session-lc-option-glyph" aria-hidden="true">
                              {lifecycleGlyph(lc)}
                            </span>
                            <span>{getLifecycleLabel(lc)}</span>
                            {active && (
                              <span className="session-lc-option-check" aria-hidden="true">
                                ✓
                              </span>
                            )}
                          </button>
                        );
                      })}
                      {session.lifecycleState !== null && (
                        <>
                          <div className="session-lc-divider" />
                          <button
                            type="button"
                            role="menuitem"
                            className="session-lc-option session-lc-option--clear"
                            onClick={() =>
                              void handleSelectSessionLifecycle(
                                session.id,
                                session.lifecycleState,
                                ""
                              )
                            }
                          >
                            <span className="session-lc-option-glyph" aria-hidden="true">
                              ×
                            </span>
                            <span>Bỏ trạng thái (None)</span>
                          </button>
                        </>
                      )}
                    </div>
                  )}
              </div>
            )}
            <StatusSpinner
              status={st}
              waitingSubagents={isWaitingSubagent}
            />
          </div>
        </div>

        {showSummary && (
          <p className="session-card-summary">{cleanedSummary}</p>
        )}

        <div className="session-card-meta">
          {pinned && <span className="pin-badge">📌 Đã ghim</span>}
          {isBranch ? (
            <span className="branch-badge">⑂ Nhánh</span>
          ) : (
            isSubOrPromotedChild && (
              <span className="subsession-badge">↳ Phiên con</span>
            )
          )}
          {groupName && (
            <span className="group-tag">
              <span aria-hidden="true">◈</span>
              <span className="group-tag-text">{groupName}</span>
            </span>
          )}
          <span className="agent-badge">
            <CodingAgentIcon agentType={session.agentType} size={13} />
            {agentDisplayName(session.agentType)}
          </span>
          {session.projectName && (
            <span className="project-tag">{session.projectName}</span>
          )}
          {session.lifecycleState && (
            <span
              className={`lifecycle-tag lifecycle-tag--${session.lifecycleState}`}
            >
              {getLifecycleLabel(session.lifecycleState)}
            </span>
          )}
          {session.updatedAt > 0 && (
            <span>{formatRelativeTime(session.updatedAt)}</span>
          )}
        </div>

        {visibleLabels.length > 0 && (
          <div className="session-card-labels">
            {visibleLabels.map((lbl) => (
              <span
                key={lbl.id}
                className={`label-chip ${getLabelColorClass(lbl.color)}`}
              >
                <span className="label-dot" aria-hidden="true" />
                <span className="label-chip-text">{lbl.name}</span>
              </span>
            ))}
            {overflowCount > 0 && (
              <span className="label-chip label-chip--overflow">
                +{overflowCount}
              </span>
            )}
          </div>
        )}

        {activeWorkflow && (
          <div
            className={`wf-inbox-strip wf-inbox-strip--${activeWorkflow.status}`}
          >
            <span className="wf-inbox-dot" aria-hidden="true" />
            <span className="wf-inbox-text">
              Workflow · {workflowRunStatusLabel(activeWorkflow.status)} ·{" "}
              {activeWorkflow.name || workflowRunProgressLabel(activeWorkflow)}
            </span>
          </div>
        )}

        {activeSubagentsSummary && (
          <div
            className={`subagent-inbox-strip ${
              activeSubagentsSummary.hasWaitingPermission
                ? "subagent-inbox-strip--warn"
                : "subagent-inbox-strip--run"
            }`}
          >
            <span
              className={`subagent-inbox-dot ${
                activeSubagentsSummary.hasWaitingPermission
                  ? "subagent-inbox-dot--warn"
                  : "subagent-inbox-dot--run"
              }`}
              aria-hidden="true"
            />
            <span className="subagent-inbox-text">
              {activeSubagentsSummary.line}
            </span>
          </div>
        )}

        {perms.length > 0 && (
          <div className="perm-alert-strip">
            <span>
              ⚠ {perms.length} quyền chờ duyệt:{" "}
              {firstPermSubagent ? `[${firstPermSubagent}] ` : ""}
              {perms[0].summary}
            </span>
          </div>
        )}
      </div>
    );
  };

  const renderThread = (thread: InboxThread) => {
    const childCount = thread.children.length;
    const childrenCollapsed =
      childCount > 0 && collapsedParentIds.has(thread.root.id);

    return (
      <div key={thread.root.id} className="inbox-thread">
        {renderSessionCard(thread.root, {
          isChild: false,
          childCount,
          childrenCollapsed,
        })}
        {!childrenCollapsed && childCount > 0 && (
          <div className="inbox-thread-children">
            {thread.children.map((child) =>
              renderSessionCard(child, {
                isChild: true,
                childCount: 0,
                childrenCollapsed: false,
              })
            )}
          </div>
        )}
      </div>
    );
  };

  return (
    <>
      <header className="top-header top-header--inbox">
        <div className="top-header-row">
          <div className="brand-row">
            <img className="brand-icon" src="/favicon.svg" alt={appName} />
            <div className="brand-text">
              <span className="brand-title">{appName}</span>
              <span className="brand-ws">
                <span className={`ws-dot ws-dot--${wsStatus}`} />
                <span>{wsLabel(wsStatus)}</span>
              </span>
            </div>
          </div>

          <div className="header-actions">
            <button
              type="button"
              className="icon-btn icon-btn--ghost"
              aria-label="Làm mới danh sách"
              title="Làm mới"
              disabled={loading}
              onClick={onRefresh}
            >
              ↻
            </button>
            <button
              type="button"
              className="icon-btn icon-btn--primary"
              aria-label="Tạo phiên mới"
              title="Tạo phiên mới"
              onClick={handleOpenCreateSession}
            >
              +
            </button>
            <button
              type="button"
              className="icon-btn"
              aria-label="Cài đặt"
              title="Cài đặt"
              onClick={onOpenSettings}
            >
              ⚙
            </button>
          </div>
        </div>

        <nav className="top-nav-row" aria-label="Điều hướng chính">
          <button
            type="button"
            className={`wf-header-btn ${
              waitingFeatureConfirmCount > 0
                ? "wf-header-btn--warn"
                : activeFeatureCount > 0
                  ? "wf-header-btn--active"
                  : ""
            }`}
            aria-label="Mở Features"
            title="Features"
            onClick={onOpenFeatures}
          >
            <span className="wf-header-label">Features</span>
            {activeFeatureCount > 0 && (
              <span className="wf-header-badge">{activeFeatureCount}</span>
            )}
          </button>
          <button
            type="button"
            className={`wf-header-btn ${
              waitingCheckpointCount > 0
                ? "wf-header-btn--warn"
                : activeWorkflowCount > 0
                  ? "wf-header-btn--active"
                  : ""
            }`}
            aria-label="Mở Workflows"
            title="Workflows"
            onClick={onOpenWorkflows}
          >
            <span className="wf-header-label">Workflows</span>
            {activeWorkflowCount > 0 && (
              <span className="wf-header-badge">{activeWorkflowCount}</span>
            )}
          </button>
          <button
            type="button"
            className={`wf-header-btn ${
              openPrCount > 0 ? "wf-header-btn--active" : ""
            }`}
            aria-label="GitHub & GitLab PR/MR"
            title="PR / MR"
            onClick={onOpenPullRequests}
          >
            <span className="wf-header-label">PR / MR</span>
            {openPrCount > 0 && (
              <span className="wf-header-badge">{openPrCount}</span>
            )}
          </button>
          <button
            type="button"
            className={`wf-header-btn ${
              activeCloneCount > 0 ? "wf-header-btn--active" : ""
            }`}
            aria-label="Quản lý dự án"
            title="Dự án"
            onClick={onOpenProjects}
          >
            <span className="wf-header-label">Dự án</span>
            {activeCloneCount > 0 && (
              <span className="wf-header-badge">{activeCloneCount}</span>
            )}
          </button>
          <button
            type="button"
            className="wf-header-btn"
            aria-label="Extensions"
            title="Extensions"
            onClick={onOpenExtensions}
          >
            <span className="wf-header-label">Ext</span>
            {extensionsCount > 0 && (
              <span className="wf-header-badge">{extensionsCount}</span>
            )}
          </button>
        </nav>
      </header>

      {error && (
        <div className="banner banner--error">
          <span>{error}</span>
          <button
            type="button"
            className="banner-dismiss"
            aria-label="Đóng thông báo"
            onClick={onDismissError}
          >
            ×
          </button>
        </div>
      )}

      <div className="inbox-controls">
        <div className="search-wrap">
          <input
            type="search"
            className="search-input"
            placeholder="Tìm phiên, dự án, nhóm, nhãn (hỗ trợ không dấu)..."
            value={search}
            onChange={(e) => setSearch(e.target.value)}
            aria-label="Tìm kiếm phiên"
          />
          {search.length > 0 && (
            <button
              type="button"
              className="search-clear"
              aria-label="Xóa tìm kiếm"
              onClick={() => setSearch("")}
            >
              ×
            </button>
          )}
        </div>

        <div className="chip-row" role="tablist" aria-label="Lọc trạng thái">
          <button
            type="button"
            className={`chip ${quickFilter === "all" ? "chip--active" : ""}`}
            onClick={() => setQuickFilter("all")}
          >
            Tất cả <span className="chip-count">{sessions.length}</span>
          </button>
          <button
            type="button"
            className={`chip ${counts.attention > 0 ? "chip--alert" : ""} ${
              quickFilter === "attention" ? "chip--active" : ""
            }`}
            onClick={() => setQuickFilter("attention")}
          >
            Cần duyệt <span className="chip-count">{counts.attention}</span>
          </button>
          <button
            type="button"
            className={`chip ${quickFilter === "running" ? "chip--active" : ""}`}
            onClick={() => setQuickFilter("running")}
          >
            Đang chạy <span className="chip-count">{counts.running}</span>
          </button>
          <button
            type="button"
            className={`chip ${counts.finished > 0 ? "chip--done" : ""} ${
              quickFilter === "finished" ? "chip--active" : ""
            }`}
            onClick={() => setQuickFilter("finished")}
          >
            Vừa xong <span className="chip-count">{counts.finished}</span>
          </button>
          <button
            type="button"
            className={`chip chip--filter-toggle ${
              filtersOpen || activeSecondaryFilterCount > 0
                ? "chip--filter-active"
                : ""
            }`}
            aria-expanded={filtersOpen}
            onClick={() => setFiltersOpen((prev) => !prev)}
          >
            <span>Lọc</span>
            {activeSecondaryFilterCount > 0 && (
              <span className="chip-count">{activeSecondaryFilterCount}</span>
            )}
          </button>
        </div>

        {!filtersOpen && activeSecondaryFilterCount > 0 && (
          <div className="inbox-active-filters">
            {selectedLifecycle !== "all" && (
              <span className="inbox-active-filter-tag">
                {getLifecycleLabel(selectedLifecycle)}
              </span>
            )}
            {selectedLabelId !== "all" && (
              <span className="inbox-active-filter-tag">
                {labelsById.get(selectedLabelId)?.name ?? "Nhãn"}
              </span>
            )}
            {selectedProject !== "all" && (
              <span className="inbox-active-filter-tag">{selectedProject}</span>
            )}
            {selectedGroupId !== "all" && (
              <span className="inbox-active-filter-tag">
                {groupsById.get(selectedGroupId)?.name ?? "Nhóm"}
              </span>
            )}
            <button
              type="button"
              className="inbox-clear-filters-btn"
              onClick={clearAllFilters}
            >
              Xóa lọc
            </button>
          </div>
        )}

        {filtersOpen && (
          <div className="inbox-secondary-filters">
            <div className="chip-row" aria-label="Lọc theo tiến độ">
              <button
                type="button"
                className={`chip ${selectedLifecycle === "all" ? "chip--active" : ""}`}
                onClick={() => setSelectedLifecycle("all")}
              >
                Mọi tiến độ
              </button>
              {SESSION_LIFECYCLE_ORDER.map((lc) => (
                <button
                  key={lc}
                  type="button"
                  className={`chip ${selectedLifecycle === lc ? "chip--active" : ""}`}
                  onClick={() =>
                    setSelectedLifecycle((prev) => (prev === lc ? "all" : lc))
                  }
                >
                  <span>{getLifecycleLabel(lc)}</span>
                  {counts.lifecycle[lc] > 0 && (
                    <span className="chip-count">{counts.lifecycle[lc]}</span>
                  )}
                </button>
              ))}
            </div>

            {labels.length > 0 && (
              <div className="chip-row" aria-label="Lọc theo nhãn">
                <button
                  type="button"
                  className={`chip ${selectedLabelId === "all" ? "chip--active" : ""}`}
                  onClick={() => setSelectedLabelId("all")}
                >
                  Mọi nhãn
                </button>
                {labels.map((label) => (
                  <button
                    key={label.id}
                    type="button"
                    className={`chip chip--label ${getLabelColorClass(label.color)} ${
                      selectedLabelId === label.id ? "chip--active" : ""
                    }`}
                    onClick={() =>
                      setSelectedLabelId((prev) =>
                        prev === label.id ? "all" : label.id
                      )
                    }
                  >
                    <span className="label-dot" aria-hidden="true" />
                    <span>{label.name}</span>
                  </button>
                ))}
              </div>
            )}

            {projectNames.length > 0 && (
              <div className="chip-row" aria-label="Lọc theo dự án">
                <button
                  type="button"
                  className={`chip ${selectedProject === "all" ? "chip--active" : ""}`}
                  onClick={() => setSelectedProject("all")}
                >
                  Mọi dự án
                </button>
                {projectNames.map((name) => (
                  <button
                    key={name}
                    type="button"
                    className={`chip ${selectedProject === name ? "chip--active" : ""}`}
                    onClick={() =>
                      setSelectedProject((prev) => (prev === name ? "all" : name))
                    }
                  >
                    {name}
                  </button>
                ))}
              </div>
            )}

            {selectedProject !== "all" && selectedProjectGroups.length > 0 && (
              <div className="chip-row" aria-label="Lọc theo nhóm">
                <button
                  type="button"
                  className={`chip ${selectedGroupId === "all" ? "chip--active" : ""}`}
                  onClick={() => setSelectedGroupId("all")}
                >
                  Mọi nhóm
                </button>
                {selectedProjectGroups.map((grp) => (
                  <button
                    key={grp.id}
                    type="button"
                    className={`chip chip--group ${
                      selectedGroupId === grp.id ? "chip--active" : ""
                    }`}
                    onClick={() =>
                      setSelectedGroupId((prev) =>
                        prev === grp.id ? "all" : grp.id
                      )
                    }
                  >
                    <span className="group-dot" aria-hidden="true" />
                    <span>{grp.name}</span>
                  </button>
                ))}
              </div>
            )}
          </div>
        )}
      </div>

      <main className="scroll-area">
        {loading && sessions.length === 0 ? (
          <div className="empty-state">
            <p className="empty-state-title">Đang tải danh sách phiên...</p>
          </div>
        ) : visibleSessions.length === 0 ? (
          <div className="empty-state">
            <p className="empty-state-title">Không có phiên phù hợp</p>
            <p className="empty-state-desc">
              {sessions.length === 0
                ? "Bấm nút + ở góc phải trên để bắt đầu phiên Antigravity mới."
                : "Thử xóa bộ lọc hoặc từ khóa tìm kiếm."}
            </p>
            <div style={{ display: "flex", gap: 8, marginTop: 6 }}>
              {sessions.length > 0 ? (
                <button
                  type="button"
                  className="btn btn--sm"
                  onClick={clearAllFilters}
                >
                  Xóa bộ lọc
                </button>
              ) : (
                <button
                  type="button"
                  className="btn btn--primary btn--sm"
                  onClick={handleOpenCreateSession}
                >
                  + Tạo phiên mới
                </button>
              )}
              <button type="button" className="btn btn--sm" onClick={onRefresh}>
                Làm mới
              </button>
            </div>
          </div>
        ) : pinnedThreads.length > 0 ? (
          <>
            <div className="inbox-section-header">
              <span>📌 Đã ghim</span>
              <span className="inbox-section-count">{pinnedSessionCount}</span>
            </div>
            {pinnedThreads.map(renderThread)}
            {unpinnedThreads.length > 0 && (
              <>
                <div className="inbox-section-header">
                  <span>Phiên khác</span>
                  <span className="inbox-section-count">
                    {unpinnedSessionCount}
                  </span>
                </div>
                {unpinnedThreads.map(renderThread)}
              </>
            )}
          </>
        ) : (
          unpinnedThreads.map(renderThread)
        )}
      </main>
    </>
  );
}
