import { useEffect, useMemo, useRef, useState } from "react";
import { setSessionLifecycle } from "../api";
import { matchesSearchQuery } from "../lib/search";
import {
  formatNotificationBadge,
  isRecentlyFinishedSession,
  stripMarkdownPreview,
} from "../lib/notifications";
import { CodingAgentIcon } from "./CodingAgentIcon";
import {
  BellIcon,
  CloseIcon,
  MenuIcon,
  MoreHorizontalIcon,
  PinIcon,
  PlusIcon,
  SearchIcon,
  SlidersIcon,
} from "./MobileIcons";
import {
  MobileNavDrawer,
  type DrawerProjectItem,
} from "./MobileNavDrawer";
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
  unreadNotificationsCount?: number;
  onOpenNotifications?: () => void;
}

function wsLabel(status: WsConnectionStatus): string {
  switch (status) {
    case "connected":
      return "Connected";
    case "reconnecting":
      return "Reconnecting...";
    case "connecting":
      return "Connecting...";
    case "disconnected":
      return "Disconnected";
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
  if (diffSec < 60) return "just now";
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) return `${diffMin}m ago`;
  const diffHr = Math.floor(diffMin / 60);
  if (diffHr < 24) return `${diffHr}h ago`;
  const diffDay = Math.floor(diffHr / 24);
  if (diffDay < 30) return `${diffDay}d ago`;
  return new Date(epochMs).toLocaleDateString("en-US");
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
  unreadNotificationsCount = 0,
  onOpenNotifications,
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
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [searchOpen, setSearchOpen] = useState(false);
  const searchInputRef = useRef<HTMLInputElement | null>(null);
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

  useEffect(() => {
    if (!filtersOpen) return;
    const handleOutside = (e: MouseEvent) => {
      const target = e.target as HTMLElement | null;
      if (target?.closest(".inbox-filter-popover-wrap")) return;
      if (target?.closest("[data-filter-toggle]")) return;
      setFiltersOpen(false);
    };
    const handleKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setFiltersOpen(false);
    };
    document.addEventListener("mousedown", handleOutside);
    document.addEventListener("keydown", handleKey);
    return () => {
      document.removeEventListener("mousedown", handleOutside);
      document.removeEventListener("keydown", handleKey);
    };
  }, [filtersOpen]);

  useEffect(() => {
    if (searchOpen) {
      const timer = window.setTimeout(() => {
        searchInputRef.current?.focus();
      }, 30);
      return () => window.clearTimeout(timer);
    }
  }, [searchOpen]);

  const activeSecondaryFilterCount =
    (selectedLifecycle !== "all" ? 1 : 0) +
    (selectedLabelId !== "all" ? 1 : 0) +
    (selectedProject !== "all" ? 1 : 0) +
    (selectedGroupId !== "all" ? 1 : 0);

  const totalActiveFilterCount =
    (quickFilter !== "all" ? 1 : 0) + activeSecondaryFilterCount;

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

  const drawerProjectItems = useMemo<DrawerProjectItem[]>(() => {
    const map = new Map<string, DrawerProjectItem>();
    for (const name of projectNames) {
      map.set(name, {
        name,
        sessionCount: 0,
        hasWaitingPermission: false,
        hasRunning: false,
      });
    }
    for (const sess of sessions) {
      const name = sess.projectName.trim();
      if (!name) continue;
      let item = map.get(name);
      if (!item) {
        item = {
          name,
          sessionCount: 0,
          hasWaitingPermission: false,
          hasRunning: false,
        };
        map.set(name, item);
      }
      item.sessionCount += 1;
      const st = effectiveStatus(
        sess,
        permsBySession.get(sess.id)?.length ?? 0,
        Boolean(streamingTurns[sess.id])
      );
      if (st === "waiting_permission") item.hasWaitingPermission = true;
      if (st === "running") item.hasRunning = true;
    }
    return Array.from(map.values()).sort((a, b) =>
      a.name.localeCompare(b.name)
    );
  }, [projectNames, sessions, permsBySession, streamingTurns]);

  const menuAlertLevel: "danger" | "warn" | null = error
    ? "danger"
    : counts.attention > 0 ||
        waitingCheckpointCount > 0 ||
        waitingFeatureConfirmCount > 0
      ? "warn"
      : null;

  const normalizedUnreadNotifications = Number.isFinite(
    unreadNotificationsCount
  )
    ? Math.max(0, Math.floor(unreadNotificationsCount))
    : unreadNotificationsCount === Number.POSITIVE_INFINITY
      ? Number.MAX_SAFE_INTEGER
      : 0;
  const notificationBadge = formatNotificationBadge(
    normalizedUnreadNotifications
  );

  const headerTitle =
    selectedProject !== "all" ? selectedProject : "All Sessions";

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
                  aria-label={`Session status: ${getLifecycleLabel(session.lifecycleState)}`}
                  title={`Status: ${getLifecycleLabel(session.lifecycleState)} — Click to change`}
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
                      aria-label="Select session status"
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
                        <span>Clear status (None)</span>
                      </button>
                    </div>
                  )}
              </div>
            ) : opts.isChild && session.lifecycleState ? (
              <span
                className={`session-lc-static-icon session-lc-icon-btn--${session.lifecycleState}`}
                title={`Status: ${getLifecycleLabel(session.lifecycleState)}`}
                aria-label={`Status: ${getLifecycleLabel(session.lifecycleState)}`}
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
                    ? `Expand ${opts.childCount} sub-sessions`
                    : `Collapse ${opts.childCount} sub-sessions`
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
                Just finished
              </span>
            )}
            {!opts.isChild && (
              <div className="session-lifecycle-popover-wrap">
                <button
                  type="button"
                  className="session-card-menu-btn"
                  aria-label={`Actions for ${title}`}
                  aria-haspopup="menu"
                  aria-expanded={
                    lifecyclePopover?.sessionId === session.id &&
                    lifecyclePopover.mode === "menu"
                  }
                  title="Session actions"
                  onClick={(e) => {
                    e.stopPropagation();
                    setLifecyclePopover((prev) =>
                      prev?.sessionId === session.id && prev.mode === "menu"
                        ? null
                        : { sessionId: session.id, mode: "menu" }
                    );
                  }}
                >
                  <MoreHorizontalIcon size={16} />
                </button>
                {lifecyclePopover?.sessionId === session.id &&
                  lifecyclePopover.mode === "menu" && (
                    <div
                      className="session-lc-popover session-lc-popover--right"
                      role="menu"
                      aria-label="Session status"
                      onClick={(e) => e.stopPropagation()}
                    >
                      <div className="session-lc-popover-heading">Status</div>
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
                            <span>Clear status (None)</span>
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
          {pinned && (
            <span className="pin-badge">
              <PinIcon size={11} />
              Pinned
            </span>
          )}
          {isBranch ? (
            <span className="branch-badge">⑂ Branch</span>
          ) : (
            isSubOrPromotedChild && (
              <span className="subsession-badge">↳ Sub-session</span>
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
              ⚠ {perms.length} pending {perms.length === 1 ? "approval" : "approvals"}:{" "}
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
      <MobileNavDrawer
        open={drawerOpen}
        appName={appName}
        wsStatus={wsStatus}
        wsStatusLabel={wsLabel(wsStatus)}
        loading={loading}
        totalSessions={sessions.length}
        selectedProject={selectedProject}
        projectItems={drawerProjectItems}
        activeFeatureCount={activeFeatureCount}
        waitingFeatureConfirmCount={waitingFeatureConfirmCount}
        activeWorkflowCount={activeWorkflowCount}
        waitingCheckpointCount={waitingCheckpointCount}
        openPrCount={openPrCount}
        activeCloneCount={activeCloneCount}
        extensionsCount={extensionsCount}
        onClose={() => setDrawerOpen(false)}
        onSelectAllSessions={() => {
          setSelectedProject("all");
          setSelectedGroupId("all");
        }}
        onSelectProject={(projectName) => {
          setSelectedProject(projectName);
          setSelectedGroupId("all");
        }}
        onOpenNewSession={handleOpenCreateSession}
        onOpenFeatures={onOpenFeatures}
        onOpenWorkflows={onOpenWorkflows}
        onOpenPullRequests={onOpenPullRequests}
        onOpenProjects={onOpenProjects}
        onOpenExtensions={onOpenExtensions}
        onOpenSettings={onOpenSettings}
        onRefresh={onRefresh}
      />

      <header className="home-topbar">
        <button
          type="button"
          className="home-topbar-icon-btn"
          aria-label="Open navigation menu"
          aria-controls="mobile-nav-drawer"
          aria-expanded={drawerOpen}
          title="Menu"
          onClick={() => setDrawerOpen(true)}
        >
          <MenuIcon size={19} />
          {menuAlertLevel && (
            <span
              className={`home-menu-dot home-menu-dot--${menuAlertLevel}`}
              aria-hidden="true"
            />
          )}
        </button>

        <button
          type="button"
          className="home-topbar-title-btn"
          title={selectedProject !== "all" ? "Click to view all sessions" : headerTitle}
          onClick={() => {
            if (selectedProject !== "all") {
              setSelectedProject("all");
              setSelectedGroupId("all");
            }
          }}
        >
          <span className={`ws-dot ws-dot--${wsStatus}`} aria-hidden="true" />
          <span className="home-topbar-title-text">{headerTitle}</span>
          <span className="home-topbar-count tabular">
            {visibleSessions.length}
          </span>
        </button>

        <div className="home-topbar-actions">
          <button
            type="button"
            className={`home-topbar-icon-btn${
              searchOpen || search.length > 0 ? " is-active" : ""
            }`}
            aria-label={searchOpen ? "Hide search" : "Search sessions"}
            aria-expanded={searchOpen || search.length > 0}
            title="Search"
            onClick={() => {
              if (searchOpen && search.length === 0) {
                setSearchOpen(false);
              } else {
                setFiltersOpen(false);
                setSearchOpen(true);
              }
            }}
          >
            <SearchIcon size={17} />
          </button>

          <div className="inbox-filter-anchor">
            <button
              type="button"
              data-filter-toggle="true"
              className={`home-topbar-icon-btn${
                filtersOpen || totalActiveFilterCount > 0 ? " is-active" : ""
              }`}
              aria-label="Filter sessions"
              aria-expanded={filtersOpen}
              title="Filters"
              onClick={() => setFiltersOpen((prev) => !prev)}
            >
              <SlidersIcon size={17} />
              {totalActiveFilterCount > 0 && (
                <span className="home-filter-badge tabular">
                  {totalActiveFilterCount}
                </span>
              )}
            </button>

            {filtersOpen && (
              <div
                className="inbox-filter-popover-wrap"
                role="dialog"
                aria-label="Filter sessions"
              >
                <div className="inbox-filter-popover-head">
                  <span className="inbox-filter-popover-title">Filters</span>
                  <div className="inbox-filter-popover-head-actions">
                    {totalActiveFilterCount > 0 && (
                      <button
                        type="button"
                        className="inbox-clear-filters-btn"
                        onClick={clearAllFilters}
                      >
                        Clear
                      </button>
                    )}
                    <button
                      type="button"
                      className="drawer-icon-btn drawer-icon-btn--sm"
                      aria-label="Close filters"
                      onClick={() => setFiltersOpen(false)}
                    >
                      <CloseIcon size={15} />
                    </button>
                  </div>
                </div>

                <div className="inbox-filter-field">
                  <span className="inbox-filter-field-label">Status</span>
                  <div className="inbox-status-grid" role="group" aria-label="Filter by status">
                    <button
                      type="button"
                      className={`chip ${quickFilter === "all" ? "chip--active" : ""}`}
                      onClick={() => setQuickFilter("all")}
                    >
                      <span>All</span>
                      <span className="chip-count tabular">{sessions.length}</span>
                    </button>
                    <button
                      type="button"
                      className={`chip ${counts.attention > 0 ? "chip--alert" : ""} ${
                        quickFilter === "attention" ? "chip--active" : ""
                      }`}
                      onClick={() => setQuickFilter("attention")}
                    >
                      <span>Needs approval</span>
                      <span className="chip-count tabular">{counts.attention}</span>
                    </button>
                    <button
                      type="button"
                      className={`chip ${quickFilter === "running" ? "chip--active" : ""}`}
                      onClick={() => setQuickFilter("running")}
                    >
                      <span>Running</span>
                      <span className="chip-count tabular">{counts.running}</span>
                    </button>
                    <button
                      type="button"
                      className={`chip ${counts.finished > 0 ? "chip--done" : ""} ${
                        quickFilter === "finished" ? "chip--active" : ""
                      }`}
                      onClick={() => setQuickFilter("finished")}
                    >
                      <span>Just finished</span>
                      <span className="chip-count tabular">{counts.finished}</span>
                    </button>
                  </div>
                </div>

                {projectNames.length > 0 && (
                  <label className="inbox-filter-field">
                    <span className="inbox-filter-field-label">Project</span>
                    <select
                      className="inbox-filter-select"
                      aria-label="Filter by project"
                      value={selectedProject}
                      onChange={(e) => setSelectedProject(e.target.value)}
                    >
                      <option value="all">All projects</option>
                      {projectNames.map((name) => (
                        <option key={name} value={name}>
                          {name}
                        </option>
                      ))}
                    </select>
                  </label>
                )}

                {selectedProject !== "all" && selectedProjectGroups.length > 0 && (
                  <label className="inbox-filter-field">
                    <span className="inbox-filter-field-label">Group</span>
                    <select
                      className="inbox-filter-select"
                      aria-label="Filter by group"
                      value={selectedGroupId}
                      onChange={(e) => setSelectedGroupId(e.target.value)}
                    >
                      <option value="all">All groups</option>
                      {selectedProjectGroups.map((grp) => (
                        <option key={grp.id} value={grp.id}>
                          {grp.name}
                        </option>
                      ))}
                    </select>
                  </label>
                )}

                <div className="inbox-filter-field">
                  <span className="inbox-filter-field-label">Lifecycle</span>
                  <div className="inbox-filter-chip-wrap" aria-label="Filter by lifecycle">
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
                          <span className="chip-count tabular">{counts.lifecycle[lc]}</span>
                        )}
                      </button>
                    ))}
                  </div>
                </div>

                {labels.length > 0 && (
                  <div className="inbox-filter-field">
                    <span className="inbox-filter-field-label">Label</span>
                    <div className="inbox-filter-chip-wrap" aria-label="Filter by label">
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
                  </div>
                )}
              </div>
            )}
          </div>

          <button
            type="button"
            className="home-topbar-icon-btn home-topbar-bell-btn"
            aria-label={
              normalizedUnreadNotifications > 0
                ? `Thông báo (${normalizedUnreadNotifications} chưa đọc)`
                : "Thông báo"
            }
            aria-haspopup="dialog"
            title="Thông báo"
            onClick={() => onOpenNotifications?.()}
          >
            <BellIcon size={17} />
            {notificationBadge && (
              <span
                className="home-bell-badge tabular"
                aria-hidden="true"
              >
                {notificationBadge}
              </span>
            )}
          </button>

          <button
            type="button"
            className="home-topbar-icon-btn home-topbar-icon-btn--primary"
            aria-label="New session"
            title="New session"
            onClick={handleOpenCreateSession}
          >
            <PlusIcon size={19} />
          </button>
        </div>
      </header>

      {error && (
        <div className="banner banner--error">
          <span>{error}</span>
          <button
            type="button"
            className="banner-dismiss"
            aria-label="Dismiss notification"
            onClick={onDismissError}
          >
            ×
          </button>
        </div>
      )}

      {(searchOpen || search.length > 0) && (
        <div className="home-search-strip">
          <div className="search-wrap">
            <input
              ref={searchInputRef}
              type="search"
              className="search-input"
              placeholder="Search sessions, projects, groups, labels..."
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              aria-label="Search sessions"
              onKeyDown={(e) => {
                if (e.key === "Escape") {
                  if (search.length > 0) {
                    setSearch("");
                  } else {
                    setSearchOpen(false);
                  }
                }
              }}
            />
            <button
              type="button"
              className="search-clear"
              aria-label={search.length > 0 ? "Clear search" : "Close search"}
              onClick={() => {
                if (search.length > 0) {
                  setSearch("");
                  searchInputRef.current?.focus();
                } else {
                  setSearchOpen(false);
                }
              }}
            >
              ×
            </button>
          </div>
        </div>
      )}

      {totalActiveFilterCount > 0 && (
        <div className="home-active-filters" aria-label="Active filters">
          {quickFilter !== "all" && (
            <span className="home-active-pill">
              <span>
                {quickFilter === "attention"
                  ? "Needs approval"
                  : quickFilter === "running"
                    ? "Running"
                    : "Just finished"}
              </span>
              <button
                type="button"
                className="home-active-pill-clear"
                aria-label="Remove status filter"
                onClick={() => setQuickFilter("all")}
              >
                ×
              </button>
            </span>
          )}
          {selectedProject !== "all" && (
            <span className="home-active-pill">
              <span>{selectedProject}</span>
              <button
                type="button"
                className="home-active-pill-clear"
                aria-label="Remove project filter"
                onClick={() => {
                  setSelectedProject("all");
                  setSelectedGroupId("all");
                }}
              >
                ×
              </button>
            </span>
          )}
          {selectedGroupId !== "all" && (
            <span className="home-active-pill">
              <span>{groupsById.get(selectedGroupId)?.name ?? "Group"}</span>
              <button
                type="button"
                className="home-active-pill-clear"
                aria-label="Remove group filter"
                onClick={() => setSelectedGroupId("all")}
              >
                ×
              </button>
            </span>
          )}
          {selectedLifecycle !== "all" && (
            <span className="home-active-pill">
              <span>{getLifecycleLabel(selectedLifecycle)}</span>
              <button
                type="button"
                className="home-active-pill-clear"
                aria-label="Remove lifecycle filter"
                onClick={() => setSelectedLifecycle("all")}
              >
                ×
              </button>
            </span>
          )}
          {selectedLabelId !== "all" && (
            <span className="home-active-pill">
              <span>{labelsById.get(selectedLabelId)?.name ?? "Label"}</span>
              <button
                type="button"
                className="home-active-pill-clear"
                aria-label="Remove label filter"
                onClick={() => setSelectedLabelId("all")}
              >
                ×
              </button>
            </span>
          )}
          <button
            type="button"
            className="inbox-clear-filters-btn"
            onClick={clearAllFilters}
          >
            Clear all
          </button>
        </div>
      )}

      <main className="scroll-area">
        {counts.attention > 0 && quickFilter === "all" && (
          <button
            type="button"
            className="inbox-attention-banner"
            onClick={() => setQuickFilter("attention")}
          >
            <span className="inbox-attention-banner-left">
              <span className="home-menu-dot-inline" aria-hidden="true" />
              <span>{counts.attention} {counts.attention === 1 ? "session needs" : "sessions need"} approval</span>
            </span>
            <span className="inbox-attention-banner-cta">View</span>
          </button>
        )}

        {loading && sessions.length === 0 ? (
          <div className="empty-state">
            <p className="empty-state-title">Loading sessions...</p>
          </div>
        ) : visibleSessions.length === 0 ? (
          <div className="empty-state">
            <p className="empty-state-title">No matching sessions</p>
            <p className="empty-state-desc">
              {sessions.length === 0
                ? "Tap the + button in the top right to start a new session."
                : "Try clearing filters or your search query."}
            </p>
            <div style={{ display: "flex", gap: 8, marginTop: 6 }}>
              {sessions.length > 0 ? (
                <button
                  type="button"
                  className="btn btn--sm"
                  onClick={clearAllFilters}
                >
                  Clear filters
                </button>
              ) : (
                <button
                  type="button"
                  className="btn btn--primary btn--sm"
                  onClick={handleOpenCreateSession}
                >
                  + New session
                </button>
              )}
              <button type="button" className="btn btn--sm" onClick={onRefresh}>
                Refresh
              </button>
            </div>
          </div>
        ) : pinnedThreads.length > 0 ? (
          <>
            <div className="inbox-section-header">
              <span className="inbox-section-label">
                <PinIcon size={12} />
                Pinned
              </span>
              <span className="inbox-section-count">{pinnedSessionCount}</span>
            </div>
            {pinnedThreads.map(renderThread)}
            {unpinnedThreads.length > 0 && (
              <>
                <div className="inbox-section-header">
                  <span>Other sessions</span>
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
