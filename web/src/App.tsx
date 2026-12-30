import { useCallback, useEffect, useMemo, useRef, useState, type MutableRefObject } from "react";
import {
  ApiError,
  clearNotifications,
  connectWebSocket,
  deleteNotification,
  formatApiError,
  getHealth,
  getNotificationPreferences,
  getNotifications,
  getState,
  getVapidPublicKey,
  logoutAuth,
  markAllNotificationsRead,
  markNotificationRead,
  refreshCodingAgentQuotas,
  refreshModels,
  reportPushPresence,
  sendTestPush,
  setKeepAwake as setKeepAwakeApi,
  setRemoteIntercept as setRemoteInterceptApi,
  subscribePush,
  unsubscribePush,
  updateNotificationPreferences,
  verifyAuth,
} from "./api";
import { AutomationJobSheet } from "./components/AutomationJobSheet";
import { NewSessionSheet } from "./components/NewSessionSheet";
import { NotificationCenterSheet } from "./components/NotificationCenterSheet";
import { PinGate } from "./components/PinGate";
import { ProjectsSheet } from "./components/ProjectsSheet";
import { ExtensionsView } from "./components/ExtensionsView";
import { FeaturesView } from "./components/FeaturesView";
import { GitView } from "./components/GitView";
import { SessionDetail } from "./components/SessionDetail";
import { SessionInbox } from "./components/SessionInbox";
import { SettingsSheet } from "./components/SettingsSheet";
import { SubagentDetail } from "./components/SubagentDetail";
import { ToastBanner } from "./components/ToastBanner";
import { VoiceSettingsModal } from "./components/VoiceSettingsModal";
import { VoiceStatusStrip } from "./components/VoiceStatusStrip";
import {
  applyNotificationPreferencesPatch,
  defaultNotificationPreferences,
  isVoiceToastAllowed,
  MAX_NOTIFICATION_RECORDS,
  normalizeNotificationRecords,
  notificationTargetToHash,
  toastDurationMs,
  toastFromVoiceEvent,
  upsertNotificationRecord,
  type ToastNotice,
} from "./lib/notifications";
import {
  VoiceRuntimeProvider,
  useVoiceRuntime,
  type VoiceViewContext,
} from "./lib/useVoiceRuntime";
import { createVoiceEventTracker, type VoiceEvent } from "./lib/voiceEvents";
import { WorkflowRunSheet } from "./components/WorkflowRunSheet";
import { WorkflowsView } from "./components/WorkflowsView";
import { WorkflowTemplateSheet } from "./components/WorkflowTemplateSheet";
import {
  hashForSession,
  hashForSubagent,
  parseRouteFromHash,
  reconcileSessionsOnPermissionResolved,
  shouldPollForSubagents,
  SUBAGENT_POLL_INTERVAL_MS,
  type ParsedHashRoute,
} from "./lib/subagents";
import {
  inferAgentTypeFromSessionId,
  isExternalPermissionId,
  mergeDiscoveredModelsIntoCatalog,
} from "./lib/agents";
import {
  hashForExtensions,
  parseExtensionsRouteFromHash,
  type ParsedExtensionsRoute,
} from "./lib/extensions";
import {
  computeFeatureBadgeCounts,
  hashForFeatures,
  parseFeatureRouteFromHash,
  removeFeatureFromList,
  upsertFeatureInList,
  type ParsedFeatureRoute,
} from "./lib/features";
import {
  hashForPrDetail,
  parsePrRouteFromHash,
  type ParsedPrRoute,
} from "./lib/gitforge";
import {
  hashForGit,
  parseGitRouteFromHash,
  type GitPanelTab,
  type ParsedGitRoute,
} from "./lib/gitPanel";
import {
  hashForWorkflows,
  parseWorkflowRouteFromHash,
  type ParsedWorkflowRoute,
  type WorkflowTab,
} from "./lib/workflows";
import {
  effectivePermissionSessionId,
  permissionBelongsToSession,
  resolveRootSession,
  type AccessEndpoint,
  type AcpEvent,
  type AgentDiscoveryStatus,
  type AgentModelCatalog,
  type AgentModelInfo,
  type AppInfo,
  type AutoApproveConfig,
  type AutomationJob,
  type AutomationRun,
  type CodingAgentQuota,
  type CodingAgentSettings,
  type EditorsSnapshot,
  type ExtensionsSummary,
  type FeatureView,
  type GitAccountPublic,
  type NotificationPreferences,
  type NotificationPreferencesPatch,
  type NotificationRecord,
  type PendingPermissionInfo,
  type Project,
  type ProjectCloneJob,
  type ServerStreamingTurn,
  type Session,
  type SessionGroup,
  type SessionLabel,
  type WatchedRepo,
  type WorkflowRun,
  type WorkflowTemplate,
  type WsConnectionStatus,
  type WsServerMessage,
} from "./types";
import { applyStreamingUpdateToTurn } from "./lib/streamingTurn";

interface NewSessionPreset {
  parentSession?: Session | null;
  workspacePath?: string;
  groupId?: string;
}

const DEFAULT_APP_INFO: AppInfo = {
  name: "Agent Desk",
  version: "0.8.0",
  defaultDataDirName: ".agent-manager",
};

const EMPTY_AUTO_APPROVE: AutoApproveConfig = {
  global: false,
  projects: {},
  sessions: {},
};

function normalizeAutoApprove(
  cfg?: AutoApproveConfig | null
): AutoApproveConfig {
  return {
    global: Boolean(cfg?.global),
    projects: cfg?.projects ? { ...cfg.projects } : {},
    sessions: cfg?.sessions ? { ...cfg.sessions } : {},
  };
}

function navigateToHash(hash: string) {
  if (window.location.hash !== hash) {
    window.location.hash = hash;
  }
}

function normalizeUnreadCount(count: number | null | undefined): number {
  if (typeof count !== "number" || !Number.isFinite(count)) return 0;
  return Math.max(0, Math.floor(count));
}

function countUnreadRecords(records: readonly NotificationRecord[]): number {
  let count = 0;
  for (const record of records) {
    if (record.readAtMs == null) count += 1;
  }
  return count;
}

function normalizeNotificationHash(rawHash: string): string {
  const trimmed = rawHash.trim();
  if (trimmed.startsWith("/#")) return trimmed.slice(1);
  if (trimmed.startsWith("#")) return trimmed;
  return `#${trimmed}`;
}

function turnsArrayToMap(
  turns: ServerStreamingTurn[]
): Record<string, ServerStreamingTurn> {
  const map: Record<string, ServerStreamingTurn> = {};
  for (const turn of turns) {
    map[turn.sessionId] = turn;
  }
  return map;
}

function titleFromPrompt(prompt: string): string {
  const line = prompt.trim().split("\n")[0]?.trim() ?? "";
  if (line.length <= 60) return line || "New session";
  return `${line.slice(0, 57)}...`;
}

function browserSupportsPush(): boolean {
  return (
    typeof window !== "undefined" &&
    "serviceWorker" in navigator &&
    "PushManager" in window &&
    "Notification" in window
  );
}

function urlBase64ToUint8Array(base64String: string): Uint8Array<ArrayBuffer> {
  const padding = "=".repeat((4 - (base64String.length % 4)) % 4);
  const base64 = (base64String + padding).replace(/-/g, "+").replace(/_/g, "/");
  const rawData = window.atob(base64);
  const output = new Uint8Array(new ArrayBuffer(rawData.length));
  for (let i = 0; i < rawData.length; i += 1) {
    output[i] = rawData.charCodeAt(i);
  }
  return output;
}

function VoiceEventBridge({
  emitterRef,
}: {
  emitterRef: MutableRefObject<
    ((events: VoiceEvent[], permissions: PendingPermissionInfo[]) => void) | null
  >;
}) {
  const { emitVoiceEvents } = useVoiceRuntime();
  useEffect(() => {
    emitterRef.current = emitVoiceEvents;
    return () => {
      emitterRef.current = null;
    };
  }, [emitVoiceEvents, emitterRef]);
  return null;
}

export function App() {
  const [booting, setBooting] = useState(true);
  const [authRequired, setAuthRequired] = useState(false);
  const [authenticated, setAuthenticated] = useState(false);
  const [authError, setAuthError] = useState<string | null>(null);

  const [appInfo, setAppInfo] = useState<AppInfo>(DEFAULT_APP_INFO);
  const [wsStatus, setWsStatus] = useState<WsConnectionStatus>("disconnected");
  const [sessions, setSessions] = useState<Session[]>([]);
  const [projects, setProjects] = useState<Project[]>([]);
  const [labels, setLabels] = useState<SessionLabel[]>([]);
  const [groups, setGroups] = useState<SessionGroup[]>([]);
  const [workflowTemplates, setWorkflowTemplates] = useState<
    WorkflowTemplate[]
  >([]);
  const [workflowRuns, setWorkflowRuns] = useState<WorkflowRun[]>([]);
  const [automationJobs, setAutomationJobs] = useState<AutomationJob[]>([]);
  const [automationRuns, setAutomationRuns] = useState<AutomationRun[]>([]);
  const [features, setFeatures] = useState<FeatureView[]>([]);
  const [pendingPermissions, setPendingPermissions] = useState<
    PendingPermissionInfo[]
  >([]);
  const [streamingTurns, setStreamingTurns] = useState<
    Record<string, ServerStreamingTurn>
  >({});
  const [availableModels, setAvailableModels] = useState<AgentModelInfo[]>([]);
  const [defaultModelId, setDefaultModelId] = useState<string | null>(null);
  const [modelsCatalog, setModelsCatalog] = useState<AgentModelCatalog>({});
  const [codingAgentSettings, setCodingAgentSettings] =
    useState<CodingAgentSettings>({ defaultAgent: "antigravity" });
  const [agentDiscoveryStatuses, setAgentDiscoveryStatuses] = useState<
    AgentDiscoveryStatus[]
  >([]);
  const [codingAgentQuotas, setCodingAgentQuotas] = useState<
    Record<string, CodingAgentQuota>
  >({});
  const [refreshingQuotas, setRefreshingQuotas] = useState(false);
  const [refreshingModels, setRefreshingModels] = useState(false);
  const [sessionErrors, setSessionErrors] = useState<Record<string, string>>(
    {}
  );
  const [keepAwake, setKeepAwake] = useState(false);
  const [remoteIntercept, setRemoteIntercept] = useState(false);
  const [autoApprove, setAutoApprove] =
    useState<AutoApproveConfig>(EMPTY_AUTO_APPROVE);
  const [pushSupported, setPushSupported] = useState(false);
  const [pushEndpoint, setPushEndpoint] = useState<string | null>(null);
  const [pushSubscribed, setPushSubscribed] = useState(false);
  const [pushBusy, setPushBusy] = useState(false);
  const [pushMessage, setPushMessage] = useState<string | null>(null);
  const [accessUrls, setAccessUrls] = useState<AccessEndpoint[]>([]);
  const [nodeName, setNodeName] = useState<string>("");
  const [defaultWorkspaceDir, setDefaultWorkspaceDir] = useState<string>("");
  const [projectCloneJobs, setProjectCloneJobs] = useState<ProjectCloneJob[]>(
    []
  );
  const [editors, setEditors] = useState<EditorsSnapshot | null>(null);
  const [hiddenProjects, setHiddenProjects] = useState<string[]>([]);
  const [openPrCount, setOpenPrCount] = useState(0);
  const [gitAccounts, setGitAccounts] = useState<GitAccountPublic[]>([]);
  const [watchedRepos, setWatchedRepos] = useState<WatchedRepo[]>([]);
  const [prRefreshSignal, setPrRefreshSignal] = useState(0);
  const [extensionsSummary, setExtensionsSummary] = useState<ExtensionsSummary>({
    subagents: [],
    skillOverlays: [],
    mcpCount: 0,
    externalCount: 0,
  });
  const [extensionsRefreshSignal, setExtensionsRefreshSignal] = useState(0);
  const [projectsSheetOpen, setProjectsSheetOpen] = useState(false);

  const [loadingState, setLoadingState] = useState(false);
  const [globalError, setGlobalError] = useState<string | null>(null);
  const [toastNotice, setToastNotice] = useState<ToastNotice | null>(null);
  const [unreadCompletedIds, setUnreadCompletedIds] = useState<Set<string>>(
    () => new Set()
  );
  const [notifications, setNotifications] = useState<NotificationRecord[]>([]);
  const [unreadNotificationsCount, setUnreadNotificationsCount] = useState(0);
  const [notificationPreferences, setNotificationPreferences] =
    useState<NotificationPreferences>(() => defaultNotificationPreferences());
  const [notificationsSheetOpen, setNotificationsSheetOpen] = useState(false);
  const [notificationsLoading, setNotificationsLoading] = useState(false);
  const [notificationsError, setNotificationsError] = useState<string | null>(
    null
  );
  const [appUpdateNotice, setAppUpdateNotice] = useState<{
    title: string;
    message: string;
  } | null>(null);
  const toastTimerRef = useRef<number | null>(null);

  const [route, setRoute] = useState<ParsedHashRoute>(() =>
    parseRouteFromHash(window.location.hash)
  );
  const [workflowRoute, setWorkflowRoute] = useState<ParsedWorkflowRoute>(() =>
    parseWorkflowRouteFromHash(window.location.hash)
  );
  const [prRoute, setPrRoute] = useState<ParsedPrRoute>(() =>
    parsePrRouteFromHash(window.location.hash)
  );
  const [gitRoute, setGitRoute] = useState<ParsedGitRoute>(() =>
    parseGitRouteFromHash(window.location.hash)
  );
  const [extRoute, setExtRoute] = useState<ParsedExtensionsRoute>(() =>
    parseExtensionsRouteFromHash(window.location.hash)
  );
  const [featureRoute, setFeatureRoute] = useState<ParsedFeatureRoute>(() =>
    parseFeatureRouteFromHash(window.location.hash)
  );
  const activeSessionId = route.sessionId;
  const activeSubagentId = route.subagentId;
  const [subagentRefreshSignal, setSubagentRefreshSignal] = useState(0);
  const [isDocumentVisible, setIsDocumentVisible] = useState(
    () =>
      typeof document === "undefined" || document.visibilityState !== "hidden"
  );
  const [sessionRefreshMap, setSessionRefreshMap] = useState<
    Record<string, number>
  >({});

  const [newSessionOpen, setNewSessionOpen] = useState(false);
  const [newSessionPreset, setNewSessionPreset] =
    useState<NewSessionPreset | null>(null);
  const [pendingCreateError, setPendingCreateError] = useState<string | null>(
    null
  );
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [workflowTemplateSheet, setWorkflowTemplateSheet] = useState<{
    open: boolean;
    template: WorkflowTemplate | null;
  }>({ open: false, template: null });
  const [workflowRunSheet, setWorkflowRunSheet] = useState<{
    open: boolean;
    templateId: string | null;
    attachSessionId: string | null;
  }>({ open: false, templateId: null, attachSessionId: null });
  const [automationJobSheet, setAutomationJobSheet] = useState<{
    open: boolean;
    job: AutomationJob | null;
    initialTemplate: WorkflowTemplate | null;
  }>({ open: false, job: null, initialTemplate: null });

  const awaitingCreateKindRef = useRef<"new" | "branch" | null>(null);
  const activeSessionIdRef = useRef<string | null>(activeSessionId);
  const activeSubagentIdRef = useRef<string | null>(activeSubagentId);
  const pushEndpointRef = useRef<string | null>(null);
  const sessionsRef = useRef<Session[]>([]);
  const pendingPermissionsRef = useRef<PendingPermissionInfo[]>([]);
  const streamingTurnsRef = useRef<Record<string, ServerStreamingTurn>>({});
  const sessionErrorsRef = useRef<Record<string, string>>({});
  const voiceTrackerRef = useRef(createVoiceEventTracker());
  const voiceInitializedRef = useRef(false);
  const voiceEmitRef = useRef<
    ((events: VoiceEvent[], permissions: PendingPermissionInfo[]) => void) | null
  >(null);
  const notificationsRef = useRef<NotificationRecord[]>([]);
  const unreadNotificationsRef = useRef(0);
  const notificationsFetchGenRef = useRef(0);
  const notificationsHydratedRef = useRef(false);
  const notificationPreferencesRef = useRef<NotificationPreferences>(
    notificationPreferences
  );
  const loadGenRef = useRef(0);
  activeSessionIdRef.current = activeSessionId;
  activeSubagentIdRef.current = activeSubagentId;
  pushEndpointRef.current = pushEndpoint;
  sessionsRef.current = sessions;
  pendingPermissionsRef.current = pendingPermissions;
  streamingTurnsRef.current = streamingTurns;
  sessionErrorsRef.current = sessionErrors;

  const applyNotificationPreferences = useCallback(
    (preferences?: NotificationPreferences | null) => {
      const normalized = applyNotificationPreferencesPatch(
        defaultNotificationPreferences(),
        preferences
      );
      notificationPreferencesRef.current = normalized;
      setNotificationPreferences(normalized);
    },
    []
  );

  const applyNotificationsSnapshot = useCallback(
    (items: readonly NotificationRecord[], unreadCount: number) => {
      const normalizedItems = normalizeNotificationRecords(items);
      const normalizedUnread = normalizeUnreadCount(unreadCount);
      notificationsRef.current = normalizedItems;
      unreadNotificationsRef.current = normalizedUnread;
      setNotifications(normalizedItems);
      setUnreadNotificationsCount(normalizedUnread);
    },
    []
  );

  const refreshNotificationsList = useCallback(async () => {
    const fetchGen = ++notificationsFetchGenRef.current;
    setNotificationsLoading(true);
    try {
      const res = await getNotifications({
        limit: MAX_NOTIFICATION_RECORDS,
      });
      if (fetchGen !== notificationsFetchGenRef.current) return;
      applyNotificationsSnapshot(
        res.notifications ?? [],
        res.unreadCount ?? 0
      );
      notificationsHydratedRef.current = true;
      setNotificationsError(null);
    } catch (err) {
      if (fetchGen !== notificationsFetchGenRef.current) return;
      const message = formatApiError(err, "Không thể tải thông báo.");
      setNotificationsError(message);
      throw new Error(message);
    } finally {
      if (fetchGen === notificationsFetchGenRef.current) {
        setNotificationsLoading(false);
      }
    }
  }, [applyNotificationsSnapshot]);

  const invalidateNotificationsFetch = useCallback(() => {
    notificationsFetchGenRef.current += 1;
    setNotificationsLoading(false);
  }, []);

  const dismissToast = useCallback(() => {
    if (toastTimerRef.current !== null) {
      window.clearTimeout(toastTimerRef.current);
      toastTimerRef.current = null;
    }
    setToastNotice(null);
  }, []);

  const clearUnreadCompleted = useCallback((sessionId: string) => {
    setUnreadCompletedIds((prev) => {
      if (!prev.has(sessionId)) return prev;
      const next = new Set(prev);
      next.delete(sessionId);
      return next;
    });
  }, []);

  const dispatchNotificationEvents = useCallback(
    (
      events: VoiceEvent[],
      nextSessions: Session[],
      nextPermissions: PendingPermissionInfo[]
    ) => {
      if (events.length === 0) return;
      voiceEmitRef.current?.(events, nextPermissions);

      const newlyCompleted: string[] = [];
      for (const ev of events) {
        if (
          ev.kind === "completed" &&
          activeSessionIdRef.current !== ev.sessionId
        ) {
          newlyCompleted.push(ev.sessionId);
        }
      }
      if (newlyCompleted.length > 0) {
        setUnreadCompletedIds((prev) => {
          let changed = false;
          const next = new Set(prev);
          for (const sid of newlyCompleted) {
            if (!next.has(sid)) {
              next.add(sid);
              changed = true;
            }
          }
          return changed ? next : prev;
        });
      }

      // Surface the highest-priority / latest allowed notification as an in-app toast.
      const toastCandidates = [
        ...events.filter((e) => e.kind === "permission"),
        ...events.filter((e) => e.kind === "error"),
        ...[...events].reverse(),
      ];
      const prioritized = toastCandidates.find((e) =>
        isVoiceToastAllowed(e.kind, notificationPreferencesRef.current)
      );
      if (!prioritized) {
        return;
      }
      const notice = toastFromVoiceEvent(
        prioritized,
        nextSessions,
        nextPermissions
      );
      setToastNotice(notice);
      if (toastTimerRef.current !== null) {
        window.clearTimeout(toastTimerRef.current);
      }
      toastTimerRef.current = window.setTimeout(() => {
        setToastNotice((cur) => (cur?.id === notice.id ? null : cur));
        toastTimerRef.current = null;
      }, toastDurationMs(notice.kind));

      if (
        typeof navigator !== "undefined" &&
        typeof navigator.vibrate === "function"
      ) {
        try {
          navigator.vibrate(
            notice.kind === "done" ? [80, 40, 80] : [120, 60, 120]
          );
        } catch {
          // Ignore vibrate restrictions on desktop/iOS browsers.
        }
      }
    },
    []
  );

  useEffect(() => {
    return () => {
      if (toastTimerRef.current !== null) {
        window.clearTimeout(toastTimerRef.current);
      }
    };
  }, []);

  const loadState = useCallback(async () => {
    const gen = ++loadGenRef.current;
    setLoadingState(true);
    try {
      const state = await getState({
        visible: !document.hidden,
        endpoint: pushEndpointRef.current,
      });
      if (gen !== loadGenRef.current) {
        return false;
      }
      const nextTurns = turnsArrayToMap(state.streamingTurns);
      sessionsRef.current = state.sessions;
      pendingPermissionsRef.current = state.pendingPermissions;
      streamingTurnsRef.current = nextTurns;
      setAppInfo(state.app);
      setSessions(state.sessions);
      setProjects(state.projects);
      setLabels(state.labels ?? []);
      setGroups(state.groups ?? []);
      setWorkflowTemplates(state.workflowTemplates ?? []);
      setWorkflowRuns(state.workflowRuns ?? []);
      setAutomationJobs(state.automationJobs ?? []);
      setAutomationRuns(state.automationRuns ?? []);
      setFeatures(state.features ?? []);
      setPendingPermissions(state.pendingPermissions);
      setStreamingTurns(nextTurns);
      setAvailableModels(state.availableModels);
      setDefaultModelId(state.defaultModelId);
      setModelsCatalog(state.modelsCatalog ?? {});
      if (state.codingAgentSettings) {
        setCodingAgentSettings(state.codingAgentSettings);
      }
      if (state.agentDiscoveryStatuses) {
        setAgentDiscoveryStatuses(state.agentDiscoveryStatuses);
      }
      if (state.codingAgentQuotas) {
        setCodingAgentQuotas(state.codingAgentQuotas);
      }
      setSessionErrors(state.sessionErrors);
      sessionErrorsRef.current = state.sessionErrors;
      applyNotificationPreferences(state.notificationPreferences);
      const stateUnread = normalizeUnreadCount(state.unreadNotificationsCount);
      unreadNotificationsRef.current = stateUnread;
      setUnreadNotificationsCount(stateUnread);
      if (!voiceInitializedRef.current) {
        voiceInitializedRef.current = true;
        voiceTrackerRef.current.seedFromSnapshot(
          state.sessions,
          state.pendingPermissions
        );
      } else {
        const voiceEvents = voiceTrackerRef.current.onSnapshotLoaded(
          state.sessions,
          state.pendingPermissions,
          state.sessionErrors
        );
        if (voiceEvents.length > 0) {
          dispatchNotificationEvents(
            voiceEvents,
            state.sessions,
            state.pendingPermissions
          );
        }
      }
      setKeepAwake(Boolean(state.keepAwake));
      setRemoteIntercept(Boolean(state.remoteIntercept));
      setAutoApprove(normalizeAutoApprove(state.autoApprove));
      setPushSupported(Boolean(state.pushSupported));
      setAccessUrls(state.accessUrls ?? []);
      setNodeName(state.nodeName ?? "");
      setDefaultWorkspaceDir(state.defaultWorkspaceDir ?? "");
      setProjectCloneJobs(state.projectCloneJobs ?? []);
      setEditors(state.editors ?? null);
      setHiddenProjects(state.hiddenProjects ?? []);
      setOpenPrCount(state.openPrCount ?? 0);
      setGitAccounts(state.gitAccounts ?? []);
      setWatchedRepos(state.watchedRepos ?? []);
      if (state.extensions) {
        setExtensionsSummary(state.extensions);
      }

      if (!notificationsHydratedRef.current) {
        setNotificationsLoading(true);
        const [notificationsOutcome, prefsOutcome] = await Promise.allSettled([
          getNotifications({ limit: MAX_NOTIFICATION_RECORDS }),
          getNotificationPreferences(),
        ]);
        if (gen !== loadGenRef.current) {
          return false;
        }
        notificationsFetchGenRef.current += 1;
        setNotificationsLoading(false);
        let notificationHydrationError: string | null = null;
        if (notificationsOutcome.status === "fulfilled") {
          applyNotificationsSnapshot(
            notificationsOutcome.value.notifications ?? [],
            notificationsOutcome.value.unreadCount ?? 0
          );
          notificationsHydratedRef.current = true;
        } else {
          notificationHydrationError = formatApiError(
            notificationsOutcome.reason,
            "Không thể tải thông báo."
          );
        }
        if (prefsOutcome.status === "fulfilled") {
          applyNotificationPreferences(prefsOutcome.value.preferences);
        } else if (!notificationHydrationError) {
          notificationHydrationError = formatApiError(
            prefsOutcome.reason,
            "Không thể tải cài đặt thông báo."
          );
        }
        setNotificationsError(notificationHydrationError);
      }

      setAuthenticated(true);
      setAuthError(null);
      setGlobalError(null);
      return true;
    } catch (err) {
      if (gen !== loadGenRef.current) {
        return false;
      }
      if (err instanceof ApiError && err.status === 401) {
        notificationsHydratedRef.current = false;
        setAuthRequired(true);
        setAuthenticated(false);
        return false;
      }
      setGlobalError(
        err instanceof Error ? err.message : "Failed to load server data."
      );
      return false;
    } finally {
      if (gen === loadGenRef.current) {
        setLoadingState(false);
      }
    }
  }, [
    applyNotificationPreferences,
    applyNotificationsSnapshot,
    dispatchNotificationEvents,
  ]);

  // Boot: handle ?token= auto-verify + strip from URL, check health, load initial state
  useEffect(() => {
    let cancelled = false;

    const boot = async () => {
      try {
        const currentUrl = new URL(window.location.href);
        const queryToken = currentUrl.searchParams.get("token");
        if (queryToken !== null) {
          currentUrl.searchParams.delete("token");
          const cleaned =
            currentUrl.pathname +
            (currentUrl.searchParams.toString()
              ? `?${currentUrl.searchParams.toString()}`
              : "") +
            currentUrl.hash;
          window.history.replaceState(null, "", cleaned);

          const trimmed = queryToken.trim();
          if (trimmed.length > 0) {
            try {
              await verifyAuth(trimmed);
            } catch (err) {
              if (!cancelled) {
                setAuthError(
                  err instanceof ApiError && err.status === 401
                    ? "Link contains an invalid PIN."
                    : "Failed to authenticate with link."
                );
              }
            }
          }
        }

        const health = await getHealth();
        if (cancelled) return;
        setAppInfo(health.app);
        setAuthRequired(health.authRequired);
        setNodeName(health.nodeName ?? "");

        await loadState();
      } catch (err) {
        if (!cancelled) {
          setGlobalError(
            err instanceof Error
              ? err.message
              : "Cannot connect to Agent Desk server."
          );
        }
      } finally {
        if (!cancelled) {
          setBooting(false);
        }
      }
    };

    void boot();
    return () => {
      cancelled = true;
    };
  }, [loadState]);

  // Hash navigation + SW notificationclick listener
  useEffect(() => {
    const onHashChange = () => {
      awaitingCreateKindRef.current = null;
      setRoute(parseRouteFromHash(window.location.hash));
      setWorkflowRoute(parseWorkflowRouteFromHash(window.location.hash));
      setPrRoute(parsePrRouteFromHash(window.location.hash));
      setGitRoute(parseGitRouteFromHash(window.location.hash));
      setExtRoute(parseExtensionsRouteFromHash(window.location.hash));
      setFeatureRoute(parseFeatureRouteFromHash(window.location.hash));
    };
    window.addEventListener("hashchange", onHashChange);

    const onSwMessage = (event: MessageEvent) => {
      const data = event.data as { type?: string; url?: string } | null;
      if (!data || data.type !== "NAVIGATE_HASH" || !data.url) return;
      try {
        const parsed = new URL(data.url, window.location.origin);
        if (parsed.hash) {
          navigateToHash(parsed.hash);
          setRoute(parseRouteFromHash(parsed.hash));
          setWorkflowRoute(parseWorkflowRouteFromHash(parsed.hash));
          setPrRoute(parsePrRouteFromHash(parsed.hash));
          setGitRoute(parseGitRouteFromHash(parsed.hash));
          setExtRoute(parseExtensionsRouteFromHash(parsed.hash));
          setFeatureRoute(parseFeatureRouteFromHash(parsed.hash));
        }
      } catch {
        // Ignore invalid navigation payload.
      }
    };

    if ("serviceWorker" in navigator) {
      navigator.serviceWorker.addEventListener("message", onSwMessage);
    }

    return () => {
      window.removeEventListener("hashchange", onHashChange);
      if ("serviceWorker" in navigator) {
        navigator.serviceWorker.removeEventListener("message", onSwMessage);
      }
    };
  }, []);

  const applyAcpEvent = useCallback(
    (event: AcpEvent) => {
      const now = Date.now();
      switch (event.kind) {
        case "sessionCreated": {
          const { sessionId, workspacePath, projectName, prompt } = event.data;
          const resolvedProject =
            projectName.trim() ||
            workspacePath.split("/").filter(Boolean).pop() ||
            "Workspace";

          const synthetic: Session = {
            id: sessionId,
            nodeId: "",
            agentType: "antigravity",
            workspacePath,
            projectName: resolvedProject,
            title: titleFromPrompt(prompt),
            status: "running",
            summary: "",
            activity: "",
            parentSessionId: "",
            labelIds: [],
            groupId: "",
            pinnedAt: null,
            lifecycleState: "active",
            model: "",
            isMultiAgent: false,
            lastCompletedAt: null,
            updatedAt: now,
          };

          setSessions((prev) => {
            const exists = prev.some((s) => s.id === sessionId);
            const next = exists
              ? prev.map((s) =>
                  s.id === sessionId
                    ? { ...s, status: "running" as const, updatedAt: now }
                    : s
                )
              : [synthetic, ...prev];
            sessionsRef.current = next;
            return next;
          });

          const nextTurns = {
            ...streamingTurnsRef.current,
            [sessionId]: {
              sessionId,
              userPrompt: prompt,
              attachments: event.data.attachments,
              assistantText: "",
              thoughtText: "",
              startedAt: now,
            },
          };
          streamingTurnsRef.current = nextTurns;
          setStreamingTurns(nextTurns);

          setSessionErrors((prev) => {
            if (!(sessionId in prev)) return prev;
            const next = { ...prev };
            delete next[sessionId];
            return next;
          });

          const navigatingFromCreate = awaitingCreateKindRef.current !== null;
          const alreadyMounted = activeSessionIdRef.current === sessionId;
          if (navigatingFromCreate) {
            awaitingCreateKindRef.current = null;
            setNewSessionOpen(false);
            setNewSessionPreset(null);
            setPendingCreateError(null);
            navigateToHash(hashForSession(sessionId));
            setRoute({ sessionId, subagentId: null });
            setWorkflowRoute({ isWorkflows: false, tab: "runs", runId: null });
            setPrRoute({ open: false, repoId: null, number: null });
            setGitRoute({ open: false, tab: "changes" });
            setExtRoute({ open: false, tab: "subagents" });
            setFeatureRoute({ isFeatures: false, featureId: null });
          }

          if (!navigatingFromCreate || alreadyMounted) {
            setSessionRefreshMap((prev) => ({
              ...prev,
              [sessionId]: (prev[sessionId] ?? 0) + 1,
            }));
          }
          void loadState();
          break;
        }

        case "sessionCreateFailed": {
          awaitingCreateKindRef.current = null;
          setPendingCreateError(event.data.error);
          break;
        }

        case "turnStarted": {
          const { sessionId, prompt, attachments } = event.data;
          voiceTrackerRef.current.onTurnStarted(sessionId);
          const nextTurns = {
            ...streamingTurnsRef.current,
            [sessionId]: {
              sessionId,
              userPrompt: prompt,
              attachments,
              assistantText: "",
              thoughtText: "",
              startedAt: now,
            },
          };
          streamingTurnsRef.current = nextTurns;
          setStreamingTurns(nextTurns);
          setSessionErrors((prev) => {
            if (!(sessionId in prev)) return prev;
            const next = { ...prev };
            delete next[sessionId];
            return next;
          });
          setSessions((prev) =>
            prev.map((s) =>
              s.id === sessionId
                ? { ...s, status: "running", updatedAt: now }
                : s
            )
          );
          break;
        }

        case "update": {
          const { sessionId, kind, text, tool } = event.data;
          if (
            kind === "agentMessageChunk" ||
            kind === "agentThoughtChunk" ||
            kind === "toolActivity" ||
            kind === "otherSummary"
          ) {
            setStreamingTurns((prev) => {
              const existing = prev[sessionId];
              if (!existing && kind === "otherSummary") {
                return prev;
              }
              const base: ServerStreamingTurn = existing ?? {
                sessionId,
                userPrompt: "",
                assistantText: "",
                thoughtText: "",
                blocks: [],
                startedAt: now,
              };
              const updated = applyStreamingUpdateToTurn(base, {
                kind,
                text,
                tool,
              });
              const next = { ...prev, [sessionId]: updated };
              streamingTurnsRef.current = next;
              return next;
            });
          }
          break;
        }

        case "permissionRequested": {
          const perm = event.data;
          const targetSessionId = effectivePermissionSessionId(perm);
          const hasParentAttribution = Boolean(perm.parentSessionId?.trim());
          const matchedParent = sessionsRef.current.find(
            (s) => s.id === targetSessionId
          );
          const subagentKnown =
            !hasParentAttribution ||
            Boolean(
              matchedParent?.subagents?.some((sub) => sub.id === perm.sessionId)
            );
          const nextPerms = [
            ...pendingPermissionsRef.current.filter((p) => p.id !== perm.id),
            perm,
          ];
          pendingPermissionsRef.current = nextPerms;
          setPendingPermissions(nextPerms);
          setSessions((prev) => {
            const next = prev.map((s) => {
              if (s.id !== targetSessionId) return s;
              const nextSubagents =
                hasParentAttribution && s.subagents
                  ? s.subagents.map((sub) =>
                      sub.id === perm.sessionId
                        ? {
                            ...sub,
                            status: "waiting_permission" as const,
                            hasPendingPermission: true,
                            updatedAt: now,
                          }
                        : sub
                    )
                  : s.subagents;
              return {
                ...s,
                status: "waiting_permission" as const,
                waitingSubagents: hasParentAttribution
                  ? true
                  : s.waitingSubagents,
                subagents: nextSubagents,
                updatedAt: now,
              };
            });
            sessionsRef.current = next;
            return next;
          });
          if (activeSubagentIdRef.current === perm.sessionId) {
            setSubagentRefreshSignal((prev) => prev + 1);
          }
          if (!matchedParent || !subagentKnown) {
            void loadState();
          }
          const permVoiceEvents = voiceTrackerRef.current.onPermissionRequested(
            perm,
            sessionsRef.current
          );
          if (permVoiceEvents.length > 0) {
            dispatchNotificationEvents(
              permVoiceEvents,
              sessionsRef.current,
              pendingPermissionsRef.current
            );
          }
          break;
        }

        case "permissionResolved": {
          const { permId, sessionId } = event.data;
          const currentPerms = pendingPermissionsRef.current;
          const resolvedPerm = currentPerms.find((p) => p.id === permId);
          const remainingPerms = currentPerms.filter((p) => p.id !== permId);
          pendingPermissionsRef.current = remainingPerms;
          setPendingPermissions(remainingPerms);

          const { isSubagentPermission } =
            reconcileSessionsOnPermissionResolved(
              sessionsRef.current,
              remainingPerms,
              streamingTurnsRef.current,
              permId,
              sessionId,
              resolvedPerm,
              now
            );
          setSessions((prev) => {
            const next = reconcileSessionsOnPermissionResolved(
              prev,
              remainingPerms,
              streamingTurnsRef.current,
              permId,
              sessionId,
              resolvedPerm,
              now
            ).sessions;
            sessionsRef.current = next;
            return next;
          });

          if (activeSubagentIdRef.current === sessionId) {
            setSubagentRefreshSignal((prev) => prev + 1);
          }
          if (
            isSubagentPermission ||
            activeSubagentIdRef.current === sessionId
          ) {
            void loadState();
          }
          break;
        }

        case "turnCompleted": {
          const { sessionId, cancelled, error } = event.data;
          const capturedAssistantText =
            streamingTurnsRef.current[sessionId]?.assistantText;
          const completedSession = sessionsRef.current.find(
            (s) => s.id === sessionId
          );
          const voiceEvents = voiceTrackerRef.current.onTurnCompleted({
            sessionId,
            cancelled: Boolean(cancelled),
            error: error ?? null,
            assistantText: capturedAssistantText,
            session: completedSession ?? null,
          });
          if (voiceEvents.length > 0) {
            dispatchNotificationEvents(
              voiceEvents,
              sessionsRef.current,
              pendingPermissionsRef.current
            );
          }
          if (sessionId in streamingTurnsRef.current) {
            const nextTurns = { ...streamingTurnsRef.current };
            delete nextTurns[sessionId];
            streamingTurnsRef.current = nextTurns;
            setStreamingTurns(nextTurns);
          } else {
            setStreamingTurns((prev) => {
              if (!(sessionId in prev)) return prev;
              const next = { ...prev };
              delete next[sessionId];
              streamingTurnsRef.current = next;
              return next;
            });
          }
          const nextPerms = pendingPermissionsRef.current.filter(
            (p) =>
              isExternalPermissionId(p.id) ||
              !permissionBelongsToSession(p, sessionId)
          );
          pendingPermissionsRef.current = nextPerms;
          setPendingPermissions(nextPerms);
          if (error) {
            setSessionErrors((prev) => ({ ...prev, [sessionId]: error }));
          }
          setSessions((prev) =>
            prev.map((s) =>
              s.id === sessionId
                ? { ...s, status: error ? "error" : "idle", updatedAt: now }
                : s
            )
          );
          setSessionRefreshMap((prev) => ({
            ...prev,
            [sessionId]: (prev[sessionId] ?? 0) + 1,
          }));
          void loadState();
          break;
        }

        case "contextUsageUpdated": {
          const { sessionId, usage } = event.data;
          setSessions((prev) =>
            prev.map((s) =>
              s.id === sessionId ? { ...s, contextUsage: usage } : s
            )
          );
          break;
        }

        case "modelsDiscovered": {
          const { agentType, sessionId, models, currentModelId } = event.data;
          const effectiveAgent =
            agentType ?? inferAgentTypeFromSessionId(sessionId);
          if (models.length > 0) {
            setModelsCatalog((prev) =>
              mergeDiscoveredModelsIntoCatalog(
                prev,
                effectiveAgent,
                models,
                currentModelId
              )
            );
          }
          if (effectiveAgent === "antigravity") {
            if (models.length > 0) {
              setAvailableModels(models);
            }
            if ((models.length > 0 || !sessionId) && currentModelId && currentModelId.trim()) {
              setDefaultModelId(currentModelId.trim());
            }
          }
          break;
        }

        case "processExited": {
          streamingTurnsRef.current = {};
          setStreamingTurns({});
          const nextPerms = pendingPermissionsRef.current.filter((p) =>
            isExternalPermissionId(p.id)
          );
          pendingPermissionsRef.current = nextPerms;
          setPendingPermissions(nextPerms);
          if (event.data.reason) {
            setGlobalError(`ACP process exited: ${event.data.reason}`);
          }
          void loadState();
          break;
        }
      }
    },
    [loadState, dispatchNotificationEvents]
  );

  // Live WebSocket connection when authenticated
  useEffect(() => {
    if (!authenticated) {
      setWsStatus("disconnected");
      return;
    }

    const conn = connectWebSocket({
      onStatusChange: setWsStatus,
      onMessage: (msg: WsServerMessage) => {
        switch (msg.type) {
          case "hello": {
            const nextTurns = turnsArrayToMap(msg.streamingTurns);
            pendingPermissionsRef.current = msg.pendingPermissions;
            streamingTurnsRef.current = nextTurns;
            setAppInfo(msg.app);
            setPendingPermissions(msg.pendingPermissions);
            setStreamingTurns(nextTurns);
            setAvailableModels(msg.availableModels);
            setDefaultModelId(msg.defaultModelId);
            setModelsCatalog(msg.modelsCatalog ?? {});
            if (msg.codingAgentSettings) {
              setCodingAgentSettings(msg.codingAgentSettings);
            }
            if (msg.agentDiscoveryStatuses) {
              setAgentDiscoveryStatuses(msg.agentDiscoveryStatuses);
            }
            if (msg.codingAgentQuotas) {
              setCodingAgentQuotas(msg.codingAgentQuotas);
            }
            setSessionErrors(msg.sessionErrors);
            if (typeof msg.keepAwake === "boolean") {
              setKeepAwake(msg.keepAwake);
            }
            if (typeof msg.remoteIntercept === "boolean") {
              setRemoteIntercept(msg.remoteIntercept);
            }
            if (msg.autoApprove) {
              setAutoApprove(normalizeAutoApprove(msg.autoApprove));
            }
            applyNotificationPreferences(msg.notificationPreferences);
            const helloUnread = normalizeUnreadCount(
              msg.unreadNotificationsCount
            );
            unreadNotificationsRef.current = helloUnread;
            setUnreadNotificationsCount(helloUnread);
            void refreshNotificationsList().catch(() => {});
            break;
          }
          case "notificationCreated": {
            invalidateNotificationsFetch();
            const nextNotifications = upsertNotificationRecord(
              notificationsRef.current,
              msg.notification
            );
            notificationsRef.current = nextNotifications;
            setNotifications(nextNotifications);
            notificationsHydratedRef.current = true;
            const nextUnread = normalizeUnreadCount(msg.unreadCount);
            unreadNotificationsRef.current = nextUnread;
            setUnreadNotificationsCount(nextUnread);
            break;
          }
          case "notificationsChanged": {
            const nextUnread = normalizeUnreadCount(msg.unreadCount);
            unreadNotificationsRef.current = nextUnread;
            setUnreadNotificationsCount(nextUnread);
            void refreshNotificationsList().catch(() => {});
            break;
          }
          case "notificationPreferencesUpdated":
            applyNotificationPreferences(msg.preferences);
            break;
          case "modelsCatalogUpdated":
            setModelsCatalog(msg.modelsCatalog ?? {});
            if (msg.agentDiscoveryStatuses) {
              setAgentDiscoveryStatuses(msg.agentDiscoveryStatuses);
            }
            setAvailableModels(msg.availableModels);
            setDefaultModelId(msg.defaultModelId);
            break;
          case "codingAgentSettingsUpdated":
            setCodingAgentSettings(msg.codingAgentSettings);
            setDefaultModelId(msg.defaultModelId);
            break;
          case "codingAgentQuotasUpdated":
            setCodingAgentQuotas(msg.codingAgentQuotas);
            break;
          case "acpEvent":
            applyAcpEvent(msg.event);
            break;
          case "keepAwakeChanged":
            setKeepAwake(msg.keepAwake);
            break;
          case "accessUrlsUpdated":
            setAccessUrls(msg.accessUrls);
            break;
          case "projectCloneJobsUpdated":
            setProjectCloneJobs(msg.projectCloneJobs ?? []);
            break;
          case "gitForgeUpdated":
            setPrRefreshSignal((prev) => prev + 1);
            void loadState();
            break;
          case "extensionsUpdated":
            setExtensionsRefreshSignal((prev) => prev + 1);
            void loadState();
            break;
          case "remoteInterceptChanged":
            setRemoteIntercept(msg.remoteIntercept);
            break;
          case "autoApproveChanged":
            setAutoApprove(normalizeAutoApprove(msg.autoApprove));
            break;
          case "resync":
            void loadState();
            if (activeSubagentIdRef.current !== null) {
              setSubagentRefreshSignal((prev) => prev + 1);
            }
            break;
        }
      },
    });

    return () => {
      conn.close();
    };
  }, [
    authenticated,
    applyAcpEvent,
    applyNotificationPreferences,
    invalidateNotificationsFetch,
    loadState,
    refreshNotificationsList,
  ]);

  const handleRefreshQuotas = useCallback(
    async (agentType?: string) => {
      if (refreshingQuotas) return;
      setRefreshingQuotas(true);
      try {
        const res = await refreshCodingAgentQuotas(agentType);
        if (res?.quotas) {
          setCodingAgentQuotas(res.quotas);
        }
      } catch (err) {
        console.warn("refresh coding agent quotas failed:", err);
      } finally {
        setRefreshingQuotas(false);
      }
    },
    [refreshingQuotas]
  );

  const handleRefreshModels = useCallback(
    async (agentType?: string) => {
      if (refreshingModels) return;
      setRefreshingModels(true);
      try {
        const res = await refreshModels(agentType);
        const { statuses, ...nextCatalog } = res ?? {};
        setModelsCatalog(nextCatalog);
        if (Array.isArray(statuses)) {
          setAgentDiscoveryStatuses(statuses);
        }
        const agy = nextCatalog?.antigravity;
        if (Array.isArray(agy)) {
          setAvailableModels(agy);
          const userAgyDefault =
            codingAgentSettings.defaultModels?.antigravity?.trim();
          const marked = agy.find((m) => m.isDefault);
          if (userAgyDefault) {
            setDefaultModelId(userAgyDefault);
          } else if (marked) {
            setDefaultModelId(marked.id);
          }
        }
      } catch (err) {
        setGlobalError(
          err instanceof Error
            ? err.message
            : "Failed to refresh model list."
        );
      } finally {
        setRefreshingModels(false);
      }
    },
    [refreshingModels, codingAgentSettings.defaultModels]
  );

  // Check existing browser PushManager subscription on mount/auth
  useEffect(() => {
    if (!authenticated) return;
    if (!browserSupportsPush()) {
      setPushEndpoint(null);
      setPushSubscribed(false);
      return;
    }

    let cancelled = false;
    const syncSubscription = async () => {
      try {
        const reg = await navigator.serviceWorker.ready;
        const existing = await reg.pushManager?.getSubscription();
        if (cancelled) return;
        if (existing?.endpoint) {
          setPushEndpoint(existing.endpoint);
          setPushSubscribed(true);
        } else {
          setPushEndpoint(null);
          setPushSubscribed(false);
        }
      } catch {
        if (!cancelled) {
          setPushEndpoint(null);
          setPushSubscribed(false);
        }
      }
    };

    void syncSubscription();
    return () => {
      cancelled = true;
    };
  }, [authenticated]);

  // Report presence while authenticated and subscribed to Web Push
  useEffect(() => {
    if (!authenticated || !pushEndpoint) return;
    const endpoint = pushEndpoint;
    const sendPresence = (visible: boolean) => {
      void reportPushPresence(endpoint, visible).catch(() => {});
    };

    sendPresence(!document.hidden);

    const onVisibilityChange = () => {
      sendPresence(!document.hidden);
    };
    const onPageHide = () => {
      sendPresence(false);
    };

    document.addEventListener("visibilitychange", onVisibilityChange);
    window.addEventListener("pagehide", onPageHide);
    const heartbeatId = window.setInterval(() => {
      if (!document.hidden) {
        sendPresence(true);
      }
    }, 6000);

    return () => {
      document.removeEventListener("visibilitychange", onVisibilityChange);
      window.removeEventListener("pagehide", onPageHide);
      window.clearInterval(heartbeatId);
    };
  }, [authenticated, pushEndpoint]);

  // Track document visibility so conditional subagent polling pauses while hidden
  useEffect(() => {
    const onVisibilityChange = () => {
      setIsDocumentVisible(document.visibilityState !== "hidden");
    };
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, []);

  const shouldPollSubagents = useMemo(
    () =>
      shouldPollForSubagents({
        authenticated,
        isVisible: isDocumentVisible,
        activeSubagentId,
        sessions,
      }),
    [authenticated, isDocumentVisible, activeSubagentId, sessions]
  );

  // Conditional 3.5s poll ONLY when tab is visible and a subagent is active or being viewed
  useEffect(() => {
    if (!shouldPollSubagents) return;
    const timer = window.setInterval(() => {
      if (document.visibilityState === "hidden") return;
      void loadState();
      if (activeSubagentIdRef.current !== null) {
        setSubagentRefreshSignal((prev) => prev + 1);
      }
    }, SUBAGENT_POLL_INTERVAL_MS);
    return () => {
      window.clearInterval(timer);
    };
  }, [shouldPollSubagents, loadState]);

  const activeSession = useMemo(() => {
    if (!activeSessionId) return null;
    return sessions.find((s) => s.id === activeSessionId) ?? null;
  }, [sessions, activeSessionId]);

  useEffect(() => {
    if (
      !booting &&
      authenticated &&
      !loadingState &&
      activeSessionId &&
      !activeSession
    ) {
      navigateToHash("#/");
      setRoute({ sessionId: null, subagentId: null });
    }
  }, [booting, authenticated, loadingState, activeSessionId, activeSession]);

  const activeSessionPermissions = useMemo(() => {
    if (!activeSessionId) return [];
    return pendingPermissions.filter((p) =>
      permissionBelongsToSession(p, activeSessionId)
    );
  }, [pendingPermissions, activeSessionId]);

  const handleSelectSession = useCallback(
    (sessionId: string) => {
      if (awaitingCreateKindRef.current === "branch") {
        awaitingCreateKindRef.current = null;
        setPendingCreateError(null);
      }
      clearUnreadCompleted(sessionId);
      navigateToHash(hashForSession(sessionId));
      setRoute({ sessionId, subagentId: null });
      setWorkflowRoute({ isWorkflows: false, tab: "runs", runId: null });
      setPrRoute({ open: false, repoId: null, number: null });
      setGitRoute({ open: false, tab: "changes" });
      setExtRoute({ open: false, tab: "subagents" });
      setFeatureRoute({ isFeatures: false, featureId: null });
    },
    [clearUnreadCompleted]
  );

  const handleSelectSubagent = useCallback(
    (parentSessionId: string, subagentId: string) => {
      if (awaitingCreateKindRef.current === "branch") {
        awaitingCreateKindRef.current = null;
        setPendingCreateError(null);
      }
      clearUnreadCompleted(parentSessionId);
      navigateToHash(hashForSubagent(parentSessionId, subagentId));
      setRoute({ sessionId: parentSessionId, subagentId });
      setWorkflowRoute({ isWorkflows: false, tab: "runs", runId: null });
      setPrRoute({ open: false, repoId: null, number: null });
      setGitRoute({ open: false, tab: "changes" });
      setExtRoute({ open: false, tab: "subagents" });
      setFeatureRoute({ isFeatures: false, featureId: null });
    },
    [clearUnreadCompleted]
  );

  const handleOpenToast = useCallback(
    (notice: ToastNotice) => {
      dismissToast();
      if (!notice.sessionId) return;
      if (notice.subagentId) {
        handleSelectSubagent(notice.sessionId, notice.subagentId);
      } else {
        handleSelectSession(notice.sessionId);
      }
    },
    [dismissToast, handleSelectSession, handleSelectSubagent]
  );

  const handleMarkNotificationRead = useCallback(async (id: string) => {
    const trimmed = id.trim();
    if (!trimmed) return;
    const previousNotifications = notificationsRef.current;
    const target = previousNotifications.find((item) => item.id === trimmed);
    if (!target || target.readAtMs != null) return;
    invalidateNotificationsFetch();
    const optimisticReadAtMs = Date.now();
    const optimisticNotifications = previousNotifications.map((item) =>
      item.id === trimmed
        ? { ...item, readAtMs: optimisticReadAtMs }
        : item
    );
    const optimisticUnread = Math.max(
      0,
      unreadNotificationsRef.current - 1
    );
    notificationsRef.current = optimisticNotifications;
    unreadNotificationsRef.current = optimisticUnread;
    setNotifications(optimisticNotifications);
    setUnreadNotificationsCount(optimisticUnread);
    setNotificationsError(null);
    try {
      const res = await markNotificationRead(trimmed);
      const serverUnread = normalizeUnreadCount(res.unreadCount);
      unreadNotificationsRef.current = serverUnread;
      setUnreadNotificationsCount(serverUnread);
      if (res.notification) {
        const updated = res.notification;
        const latest = notificationsRef.current;
        const exists = latest.some((item) => item.id === updated.id);
        const next = exists
          ? latest.map((item) => (item.id === updated.id ? updated : item))
          : upsertNotificationRecord(latest, updated);
        notificationsRef.current = next;
        setNotifications(next);
      }
    } catch (err) {
      const latest = notificationsRef.current;
      const rolledBack = latest.map((item) =>
        item.id === trimmed && item.readAtMs === optimisticReadAtMs
          ? { ...item, readAtMs: target.readAtMs }
          : item
      );
      const rolledBackUnread = countUnreadRecords(rolledBack);
      notificationsRef.current = rolledBack;
      unreadNotificationsRef.current = rolledBackUnread;
      setNotifications(rolledBack);
      setUnreadNotificationsCount(rolledBackUnread);
      const message = formatApiError(
        err,
        "Không thể đánh dấu thông báo đã đọc."
      );
      setNotificationsError(message);
      throw new Error(message);
    }
  }, [invalidateNotificationsFetch]);

  const handleMarkAllNotificationsRead = useCallback(async () => {
    const previousNotifications = notificationsRef.current;
    if (
      unreadNotificationsRef.current === 0 &&
      !previousNotifications.some((item) => item.readAtMs == null)
    ) {
      return;
    }
    invalidateNotificationsFetch();
    const optimisticReadAtMs = Date.now();
    const previousById = new Map(
      previousNotifications.map((item) => [item.id, item])
    );
    const optimisticNotifications = previousNotifications.map((item) =>
      item.readAtMs == null
        ? { ...item, readAtMs: optimisticReadAtMs }
        : item
    );
    notificationsRef.current = optimisticNotifications;
    unreadNotificationsRef.current = 0;
    setNotifications(optimisticNotifications);
    setUnreadNotificationsCount(0);
    setNotificationsError(null);
    try {
      const res = await markAllNotificationsRead();
      const serverUnread = normalizeUnreadCount(res.unreadCount);
      unreadNotificationsRef.current = serverUnread;
      setUnreadNotificationsCount(serverUnread);
    } catch (err) {
      const latest = notificationsRef.current;
      const rolledBack = latest.map((item) => {
        if (item.readAtMs !== optimisticReadAtMs) return item;
        const previous = previousById.get(item.id);
        if (previous && previous.readAtMs == null) {
          return { ...item, readAtMs: previous.readAtMs };
        }
        return item;
      });
      const rolledBackUnread = countUnreadRecords(rolledBack);
      notificationsRef.current = rolledBack;
      unreadNotificationsRef.current = rolledBackUnread;
      setNotifications(rolledBack);
      setUnreadNotificationsCount(rolledBackUnread);
      const message = formatApiError(
        err,
        "Không thể đánh dấu tất cả thông báo đã đọc."
      );
      setNotificationsError(message);
      throw new Error(message);
    }
  }, [invalidateNotificationsFetch]);

  const handleDeleteNotification = useCallback(async (id: string) => {
    const trimmed = id.trim();
    if (!trimmed) return;
    const previousNotifications = notificationsRef.current;
    const target = previousNotifications.find((item) => item.id === trimmed);
    if (!target) return;
    invalidateNotificationsFetch();
    const optimisticNotifications = previousNotifications.filter(
      (item) => item.id !== trimmed
    );
    const optimisticUnread =
      target.readAtMs == null
        ? Math.max(0, unreadNotificationsRef.current - 1)
        : unreadNotificationsRef.current;
    notificationsRef.current = optimisticNotifications;
    unreadNotificationsRef.current = optimisticUnread;
    setNotifications(optimisticNotifications);
    setUnreadNotificationsCount(optimisticUnread);
    setNotificationsError(null);
    try {
      const res = await deleteNotification(trimmed);
      const serverUnread = normalizeUnreadCount(res.unreadCount);
      unreadNotificationsRef.current = serverUnread;
      setUnreadNotificationsCount(serverUnread);
    } catch (err) {
      const latest = notificationsRef.current;
      const previousIds = new Set(
        previousNotifications.map((item) => item.id)
      );
      const newNotifications = latest.filter(
        (item) => !previousIds.has(item.id)
      );
      const rolledBack = normalizeNotificationRecords([
        ...newNotifications,
        ...previousNotifications,
      ]);
      const rolledBackUnread = countUnreadRecords(rolledBack);
      notificationsRef.current = rolledBack;
      unreadNotificationsRef.current = rolledBackUnread;
      setNotifications(rolledBack);
      setUnreadNotificationsCount(rolledBackUnread);
      const message = formatApiError(err, "Không thể xoá thông báo.");
      setNotificationsError(message);
      throw new Error(message);
    }
  }, [invalidateNotificationsFetch]);

  const handleClearNotifications = useCallback(async () => {
    const previousNotifications = notificationsRef.current;
    if (previousNotifications.length === 0) return;
    invalidateNotificationsFetch();
    notificationsRef.current = [];
    unreadNotificationsRef.current = 0;
    setNotifications([]);
    setUnreadNotificationsCount(0);
    setNotificationsError(null);
    try {
      const res = await clearNotifications();
      const serverUnread = normalizeUnreadCount(res.unreadCount);
      unreadNotificationsRef.current = serverUnread;
      setUnreadNotificationsCount(serverUnread);
    } catch (err) {
      const latest = notificationsRef.current;
      const previousIds = new Set(
        previousNotifications.map((item) => item.id)
      );
      const newNotifications = latest.filter(
        (item) => !previousIds.has(item.id)
      );
      const rolledBack = normalizeNotificationRecords([
        ...newNotifications,
        ...previousNotifications,
      ]);
      const rolledBackUnread = countUnreadRecords(rolledBack);
      notificationsRef.current = rolledBack;
      unreadNotificationsRef.current = rolledBackUnread;
      setNotifications(rolledBack);
      setUnreadNotificationsCount(rolledBackUnread);
      const message = formatApiError(
        err,
        "Không thể xoá tất cả thông báo."
      );
      setNotificationsError(message);
      throw new Error(message);
    }
  }, [invalidateNotificationsFetch]);

  const handleUpdateNotificationPreferences = useCallback(
    async (patch: NotificationPreferencesPatch) => {
      const previousPreferences = notificationPreferencesRef.current;
      const optimisticPreferences = applyNotificationPreferencesPatch(
        previousPreferences,
        patch
      );
      notificationPreferencesRef.current = optimisticPreferences;
      setNotificationPreferences(optimisticPreferences);
      try {
        const res = await updateNotificationPreferences(patch);
        applyNotificationPreferences(res.preferences);
      } catch (err) {
        if (notificationPreferencesRef.current === optimisticPreferences) {
          notificationPreferencesRef.current = previousPreferences;
          setNotificationPreferences(previousPreferences);
        }
        const message = formatApiError(
          err,
          "Không thể lưu cài đặt thông báo."
        );
        throw new Error(message);
      }
    },
    [applyNotificationPreferences]
  );

  const handleOpenNotifications = useCallback(() => {
    setNotificationsSheetOpen(true);
    void refreshNotificationsList().catch(() => {});
  }, [refreshNotificationsList]);

  const handleOpenNotification = useCallback(
    (record: NotificationRecord) => {
      if (record.readAtMs == null) {
        void handleMarkNotificationRead(record.id).catch(() => {});
      }
      const target = record.target;
      if (record.kind === "app_update" || target?.type === "app_update") {
        const version =
          target?.type === "app_update" ? target.version.trim() : "";
        const title =
          record.title.trim() ||
          (version
            ? `Đã có bản cập nhật Agent Desk v${version}`
            : "Đã có bản cập nhật Agent Desk");
        const body = record.body.trim();
        setAppUpdateNotice({
          title,
          message:
            body ||
            `Mở Agent Desk trên máy Mac để tải và cài đặt bản cập nhật${
              version ? ` v${version}` : ""
            }. Trang Mobile PWA sẽ tự cập nhật sau khi kết nối lại máy chủ.`,
        });
        return;
      }
      setAppUpdateNotice(null);
      const hash = normalizeNotificationHash(
        notificationTargetToHash(target)
      );
      awaitingCreateKindRef.current = null;
      navigateToHash(hash);
      const nextRoute = parseRouteFromHash(hash);
      setRoute(nextRoute);
      setWorkflowRoute(parseWorkflowRouteFromHash(hash));
      setPrRoute(parsePrRouteFromHash(hash));
      setGitRoute(parseGitRouteFromHash(hash));
      setExtRoute(parseExtensionsRouteFromHash(hash));
      setFeatureRoute(parseFeatureRouteFromHash(hash));
      if (nextRoute.sessionId) {
        clearUnreadCompleted(nextRoute.sessionId);
      }
    },
    [clearUnreadCompleted, handleMarkNotificationRead]
  );

  const handleBackToInbox = useCallback(() => {
    if (awaitingCreateKindRef.current === "branch") {
      awaitingCreateKindRef.current = null;
      setPendingCreateError(null);
    }
    navigateToHash("#/");
    setRoute({ sessionId: null, subagentId: null });
    setWorkflowRoute({ isWorkflows: false, tab: "runs", runId: null });
    setPrRoute({ open: false, repoId: null, number: null });
    setGitRoute({ open: false, tab: "changes" });
    setExtRoute({ open: false, tab: "subagents" });
    setFeatureRoute({ isFeatures: false, featureId: null });
  }, []);

  const handleNavigateWorkflows = useCallback(
    (opts?: { tab?: WorkflowTab; runId?: string | null }) => {
      if (awaitingCreateKindRef.current === "branch") {
        awaitingCreateKindRef.current = null;
        setPendingCreateError(null);
      }
      const nextHash = hashForWorkflows(opts);
      navigateToHash(nextHash);
      setRoute({ sessionId: null, subagentId: null });
      setPrRoute({ open: false, repoId: null, number: null });
      setGitRoute({ open: false, tab: "changes" });
      setExtRoute({ open: false, tab: "subagents" });
      setFeatureRoute({ isFeatures: false, featureId: null });
      setWorkflowRoute(parseWorkflowRouteFromHash(nextHash));
    },
    []
  );

  const handleNavigateFeatures = useCallback((featureId: string | null) => {
    if (awaitingCreateKindRef.current === "branch") {
      awaitingCreateKindRef.current = null;
      setPendingCreateError(null);
    }
    const cleanId = featureId?.trim() || null;
    const nextHash = hashForFeatures(cleanId);
    navigateToHash(nextHash);
    setRoute({ sessionId: null, subagentId: null });
    setWorkflowRoute({ isWorkflows: false, tab: "runs", runId: null });
    setPrRoute({ open: false, repoId: null, number: null });
    setGitRoute({ open: false, tab: "changes" });
    setExtRoute({ open: false, tab: "subagents" });
    setFeatureRoute({ isFeatures: true, featureId: cleanId });
  }, []);

  const handleBackToParentSession = useCallback((parentSessionId: string) => {
    navigateToHash(hashForSession(parentSessionId));
    setRoute({ sessionId: parentSessionId, subagentId: null });
    setWorkflowRoute({ isWorkflows: false, tab: "runs", runId: null });
    setPrRoute({ open: false, repoId: null, number: null });
    setGitRoute({ open: false, tab: "changes" });
    setExtRoute({ open: false, tab: "subagents" });
    setFeatureRoute({ isFeatures: false, featureId: null });
  }, []);

  const handleSelectGitTab = useCallback((tab: GitPanelTab) => {
    if (awaitingCreateKindRef.current === "branch") {
      awaitingCreateKindRef.current = null;
      setPendingCreateError(null);
    }
    const nextHash = hashForGit(tab);
    navigateToHash(nextHash);
    setRoute({ sessionId: null, subagentId: null });
    setWorkflowRoute({ isWorkflows: false, tab: "runs", runId: null });
    setPrRoute({ open: false, repoId: null, number: null });
    setGitRoute({ open: true, tab });
    setExtRoute({ open: false, tab: "subagents" });
    setFeatureRoute({ isFeatures: false, featureId: null });
  }, []);

  const handleSelectGitPr = useCallback((repoId: string, number: number) => {
    if (awaitingCreateKindRef.current === "branch") {
      awaitingCreateKindRef.current = null;
      setPendingCreateError(null);
    }
    const nextHash = hashForPrDetail(repoId, number);
    navigateToHash(nextHash);
    setRoute({ sessionId: null, subagentId: null });
    setWorkflowRoute({ isWorkflows: false, tab: "runs", runId: null });
    setPrRoute({ open: true, repoId, number });
    setGitRoute({ open: true, tab: "prs" });
    setExtRoute({ open: false, tab: "subagents" });
    setFeatureRoute({ isFeatures: false, featureId: null });
  }, []);

  const handleGitPrBackToList = useCallback(() => {
    const nextHash = hashForGit("prs");
    navigateToHash(nextHash);
    setRoute({ sessionId: null, subagentId: null });
    setWorkflowRoute({ isWorkflows: false, tab: "runs", runId: null });
    setPrRoute({ open: false, repoId: null, number: null });
    setGitRoute({ open: true, tab: "prs" });
    setExtRoute({ open: false, tab: "subagents" });
    setFeatureRoute({ isFeatures: false, featureId: null });
  }, []);

  const handleMetadataUpdated = useCallback(async () => {
    await loadState();
  }, [loadState]);

  const handleFeatureUpserted = useCallback((next: FeatureView) => {
    setFeatures((prev) => upsertFeatureInList(prev, next));
  }, []);

  const handleFeatureDeleted = useCallback((id: string) => {
    setFeatures((prev) => removeFeatureFromList(prev, id));
  }, []);

  const handleSessionPatched = useCallback((updated: Session) => {
    loadGenRef.current += 1;
    setLoadingState(false);
    setSessions((prev) => {
      const exists = prev.some((s) => s.id === updated.id);
      if (!exists) return [updated, ...prev];
      return prev.map((s) => (s.id === updated.id ? updated : s));
    });
  }, []);

  const handleLabelUpserted = useCallback((label: SessionLabel) => {
    loadGenRef.current += 1;
    setLoadingState(false);
    setLabels((prev) => {
      const exists = prev.some((l) => l.id === label.id);
      const next = exists
        ? prev.map((l) => (l.id === label.id ? label : l))
        : [...prev, label];
      return [...next].sort(
        (a, b) =>
          a.name.localeCompare(b.name, undefined, { sensitivity: "base" }) ||
          a.id.localeCompare(b.id)
      );
    });
  }, []);

  const handleLabelDeleted = useCallback((deletedLabelId: string) => {
    loadGenRef.current += 1;
    setLoadingState(false);
    setLabels((prev) => prev.filter((l) => l.id !== deletedLabelId));
    setSessions((prev) =>
      prev.map((s) =>
        s.labelIds.includes(deletedLabelId)
          ? {
              ...s,
              labelIds: s.labelIds.filter((id) => id !== deletedLabelId),
            }
          : s
      )
    );
  }, []);

  const handleGroupUpserted = useCallback((group: SessionGroup) => {
    loadGenRef.current += 1;
    setLoadingState(false);
    setGroups((prev) => {
      const exists = prev.some((g) => g.id === group.id);
      const next = exists
        ? prev.map((g) => (g.id === group.id ? group : g))
        : [...prev, group];
      return [...next].sort(
        (a, b) =>
          a.projectId.localeCompare(b.projectId) ||
          a.name.localeCompare(b.name, undefined, { sensitivity: "base" }) ||
          a.name.localeCompare(b.name) ||
          a.id.localeCompare(b.id)
      );
    });
  }, []);

  const handleGroupDeleted = useCallback((deletedGroupId: string) => {
    loadGenRef.current += 1;
    setLoadingState(false);
    setGroups((prev) => prev.filter((g) => g.id !== deletedGroupId));
    setSessions((prev) =>
      prev.map((s) =>
        s.groupId === deletedGroupId ? { ...s, groupId: "" } : s
      )
    );
  }, []);

  const handleSessionDeleted = useCallback(
    async (deletedId: string) => {
      loadGenRef.current += 1;
      setLoadingState(false);
      setSessions((prev) =>
        prev
          .filter((s) => s.id !== deletedId)
          .map((s) =>
            s.parentSessionId === deletedId ? { ...s, parentSessionId: "" } : s
          )
      );
      setPendingPermissions((prev) =>
        prev.filter((p) => !permissionBelongsToSession(p, deletedId))
      );
      setSessionErrors((prev) => {
        if (!(deletedId in prev)) return prev;
        const next = { ...prev };
        delete next[deletedId];
        return next;
      });
      navigateToHash("#/");
      setRoute({ sessionId: null, subagentId: null });
      setWorkflowRoute({ isWorkflows: false, tab: "runs", runId: null });
      setPrRoute({ open: false, repoId: null, number: null });
      setGitRoute({ open: false, tab: "changes" });
      setExtRoute({ open: false, tab: "subagents" });
      setFeatureRoute({ isFeatures: false, featureId: null });
      await loadState();
    },
    [loadState]
  );

  const handleToggleRemoteIntercept = async () => {
    const res = await setRemoteInterceptApi(!remoteIntercept);
    setRemoteIntercept(res.remoteIntercept);
  };

  const handleEnableKeepAwake = async () => {
    try {
      const res = await setKeepAwakeApi(true);
      setKeepAwake(res.keepAwake);
    } catch (err) {
      setGlobalError(
        err instanceof ApiError
          ? err.message
          : "Cannot enable Keep-Awake right now."
      );
    }
  };

  const handleTogglePush = async () => {
    if (pushBusy) return;

    if (pushSubscribed) {
      setPushBusy(true);
      setPushMessage(null);
      try {
        let endpoint = pushEndpoint;
        if (browserSupportsPush()) {
          const reg = await navigator.serviceWorker.ready;
          const existing = await reg.pushManager.getSubscription();
          if (existing) {
            endpoint = existing.endpoint || endpoint;
            await existing.unsubscribe();
          }
        }
        if (endpoint) {
          await unsubscribePush(endpoint);
        }
        setPushEndpoint(null);
        setPushSubscribed(false);
        setPushMessage("Push notifications disabled on this device.");
      } catch (err) {
        setPushMessage(
          err instanceof Error
            ? err.message
            : "Failed to disable push notifications."
        );
      } finally {
        setPushBusy(false);
      }
      return;
    }

    if (!browserSupportsPush()) {
      setPushMessage("This browser does not support Web Push.");
      return;
    }

    setPushBusy(true);
    setPushMessage(null);
    try {
      // Request permission immediately within the user click gesture for iOS Safari.
      const permission =
        Notification.permission === "granted"
          ? "granted"
          : await Notification.requestPermission();
      if (permission !== "granted") {
        setPushMessage("Notification permission was denied in the browser.");
        return;
      }

      const [{ publicKey }, reg] = await Promise.all([
        getVapidPublicKey(),
        navigator.serviceWorker.ready,
      ]);
      let sub = await reg.pushManager.getSubscription();
      if (!sub) {
        sub = await reg.pushManager.subscribe({
          userVisibleOnly: true,
          applicationServerKey: urlBase64ToUint8Array(publicKey),
        });
      }

      const json = sub.toJSON();
      const p256dh = json.keys?.p256dh?.trim() ?? "";
      const auth = json.keys?.auth?.trim() ?? "";
      if (!sub.endpoint || !p256dh || !auth) {
        throw new Error(
          "Browser did not provide required Web Push keys (p256dh/auth)."
        );
      }

      await subscribePush({
        endpoint: sub.endpoint,
        keys: { p256dh, auth },
        userAgent: navigator.userAgent,
      });

      setPushEndpoint(sub.endpoint);
      setPushSubscribed(true);
      setPushMessage("Push notifications enabled on this device.");
    } catch (err) {
      setPushMessage(
        err instanceof Error ? err.message : "Failed to enable push notifications."
      );
    } finally {
      setPushBusy(false);
    }
  };

  const handleSendTestPush = async () => {
    if (pushBusy) return;
    setPushBusy(true);
    setPushMessage(null);
    try {
      const res = await sendTestPush();
      if (res.sent > 0) {
        setPushMessage(
          res.error
            ? `Test sent to ${res.sent} device(s) (error: ${res.error})`
            : `Test sent to ${res.sent} device(s)`
        );
      } else if (res.error) {
        setPushMessage(`Failed to send test: ${res.error}`);
      } else {
        setPushMessage("No devices are subscribed to notifications.");
      }
    } catch (err) {
      setPushMessage(
        err instanceof Error ? err.message : "Failed to send test notification."
      );
    } finally {
      setPushBusy(false);
    }
  };

  const handleLogout = async () => {
    await logoutAuth();
    setAuthError(null);
    setAuthenticated(false);
    setAuthRequired(true);
    notificationsHydratedRef.current = false;
    invalidateNotificationsFetch();
    applyNotificationsSnapshot([], 0);
    applyNotificationPreferences(null);
    setNotificationsError(null);
    setNotificationsSheetOpen(false);
    setAppUpdateNotice(null);
    setRoute({ sessionId: null, subagentId: null });
    setWorkflowRoute({ isWorkflows: false, tab: "runs", runId: null });
    setPrRoute({ open: false, repoId: null, number: null });
    setGitRoute({ open: false, tab: "changes" });
    setExtRoute({ open: false, tab: "subagents" });
    setFeatureRoute({ isFeatures: false, featureId: null });
    navigateToHash("#/");
  };

  const handleMarkNewSessionSubmitting = useCallback((active: boolean) => {
    awaitingCreateKindRef.current = active ? "new" : null;
  }, []);

  const handleMarkBranchSubmitting = useCallback((active: boolean) => {
    awaitingCreateKindRef.current = active ? "branch" : null;
  }, []);

  const handleOpenNewSession = useCallback(
    (preset?: { workspacePath?: string; groupId?: string }) => {
      setNewSessionPreset(preset ?? null);
      setPendingCreateError(null);
      setNewSessionOpen(true);
    },
    []
  );

  const handleOpenSubSession = useCallback((targetSession: Session) => {
    const byId = new Map(sessionsRef.current.map((s) => [s.id, s]));
    const rootParent = resolveRootSession(byId, targetSession);
    setFeatureRoute({ isFeatures: false, featureId: null });
    setNewSessionPreset({ parentSession: rootParent });
    setPendingCreateError(null);
    setNewSessionOpen(true);
  }, []);

  const {
    activeCount: activeFeatureCount,
    waitingConfirmCount: waitingFeatureConfirmCount,
  } = useMemo(() => computeFeatureBadgeCounts(features), [features]);

  const voiceViewContext: VoiceViewContext = useMemo(
    () =>
      activeSession && activeSubagentId
        ? {
            screen: "subagent",
            activeSessionId: activeSession.id,
            activeSubagentId,
          }
        : activeSession
          ? {
              screen: "chat",
              activeSessionId: activeSession.id,
              activeSubagentId: null,
            }
          : {
              screen: "other",
              activeSessionId: null,
              activeSubagentId: null,
            },
    [activeSession, activeSubagentId]
  );

  if (booting) {
    return (
      <div className="app-shell">
        <div className="center-screen">
          <img className="pin-logo" src="/favicon.svg" alt={appInfo.name} />
          <p className="pin-subtitle" style={{ marginTop: 12 }}>
            Connecting to {appInfo.name}...
          </p>
        </div>
      </div>
    );
  }

  if (authRequired && !authenticated) {
    return (
      <div className="app-shell">
        <PinGate
          appName={appInfo.name}
          appVersion={appInfo.version}
          initialError={authError}
          onAuthenticated={() => {
            setAuthError(null);
            void loadState();
          }}
        />
      </div>
    );
  }

  return (
    <VoiceRuntimeProvider viewContext={voiceViewContext}>
      <VoiceEventBridge emitterRef={voiceEmitRef} />
      <div className="app-shell">
        <ToastBanner
          toast={toastNotice}
          onOpen={handleOpenToast}
          onDismiss={dismissToast}
        />
        {appUpdateNotice && (
          <div className="banner banner--info app-update-banner" role="status">
            <div className="app-update-banner-copy">
              <span className="app-update-banner-title">
                {appUpdateNotice.title}
              </span>
              <span className="app-update-banner-desc">
                {appUpdateNotice.message}
              </span>
            </div>
            <button
              type="button"
              className="banner-dismiss"
              aria-label="Đóng thông báo cập nhật"
              onClick={() => setAppUpdateNotice(null)}
            >
              ×
            </button>
          </div>
        )}
        {!activeSession && <VoiceStatusStrip compact />}
        {activeSession && activeSubagentId ? (
        <SubagentDetail
          key={`${activeSession.id}:${activeSubagentId}`}
          parentSession={activeSession}
          subagentId={activeSubagentId}
          pendingPermissions={activeSessionPermissions}
          refreshSignal={subagentRefreshSignal}
          onBackToParent={() => handleBackToParentSession(activeSession.id)}
          onSubagentStateChanged={handleMetadataUpdated}
        />
      ) : activeSession ? (
        <SessionDetail
          key={activeSession.id}
          session={activeSession}
          sessions={sessions}
          labels={labels}
          groups={groups}
          projects={projects}
          pendingPermissions={activeSessionPermissions}
          streamingTurn={streamingTurns[activeSession.id] ?? null}
          streamingTurns={streamingTurns}
          availableModels={availableModels}
          defaultModelId={defaultModelId}
          modelsCatalog={modelsCatalog}
          refreshingModels={refreshingModels}
          onRefreshModels={handleRefreshModels}
          sessionError={sessionErrors[activeSession.id] ?? null}
          refreshSignal={sessionRefreshMap[activeSession.id] ?? 0}
          autoApprove={autoApprove}
          workflowRuns={workflowRuns}
          workflowTemplates={workflowTemplates}
          editors={editors}
          extensionsSummary={extensionsSummary}
          pendingCreateError={pendingCreateError}
          onClearPendingCreateError={() => setPendingCreateError(null)}
          onMarkBranchSubmitting={handleMarkBranchSubmitting}
          onAutoApproveUpdated={(next) =>
            setAutoApprove(normalizeAutoApprove(next))
          }
          onSessionPatched={handleSessionPatched}
          onLabelUpserted={handleLabelUpserted}
          onMetadataUpdated={handleMetadataUpdated}
          onSessionDeleted={handleSessionDeleted}
          onSelectSession={handleSelectSession}
          onOpenSubSession={handleOpenSubSession}
          onOpenSubagent={handleSelectSubagent}
          onOpenWorkflowRun={(runId) =>
            handleNavigateWorkflows({ tab: "runs", runId })
          }
          onOpenRunWorkflow={(attachSessionId) =>
            setWorkflowRunSheet({
              open: true,
              templateId: null,
              attachSessionId,
            })
          }
          onBack={handleBackToInbox}
          onClearSessionError={() => {
            setSessionErrors((prev) => {
              if (!(activeSession.id in prev)) return prev;
              const next = { ...prev };
              delete next[activeSession.id];
              return next;
            });
          }}
        />
      ) : extRoute.open ? (
        <ExtensionsView
          tab={extRoute.tab}
          projects={projects}
          refreshSignal={extensionsRefreshSignal}
          onChangeTab={(nextTab) => {
            const hash = hashForExtensions(nextTab);
            navigateToHash(hash);
            setExtRoute({ open: true, tab: nextTab });
          }}
          onBackToInbox={handleBackToInbox}
          onStateChanged={handleMetadataUpdated}
        />
      ) : gitRoute.open || prRoute.open ? (
        <GitView
          projects={projects}
          tab={gitRoute.open ? gitRoute.tab : "prs"}
          selectedPrRepoId={prRoute.open ? prRoute.repoId : null}
          selectedPrNumber={prRoute.open ? prRoute.number : null}
          accounts={gitAccounts}
          watchedRepos={watchedRepos}
          prRefreshSignal={prRefreshSignal}
          onChangeTab={handleSelectGitTab}
          onSelectPr={handleSelectGitPr}
          onBackToList={handleGitPrBackToList}
          onBackToInbox={handleBackToInbox}
          onOpenGitSettings={() => setSettingsOpen(true)}
          onStateChanged={handleMetadataUpdated}
        />
      ) : workflowRoute.isWorkflows ? (
        <WorkflowsView
          tab={workflowRoute.tab}
          selectedRunId={workflowRoute.runId}
          templates={workflowTemplates}
          runs={workflowRuns}
          sessions={sessions}
          projects={projects}
          availableModels={availableModels}
          defaultModelId={defaultModelId}
          streamingTurns={streamingTurns}
          automationJobs={automationJobs}
          automationRuns={automationRuns}
          keepAwake={keepAwake}
          loading={loadingState}
          onBackToInbox={handleBackToInbox}
          onChangeTab={(nextTab) =>
            handleNavigateWorkflows({ tab: nextTab, runId: null })
          }
          onSelectRun={(runId) =>
            handleNavigateWorkflows({ tab: "runs", runId })
          }
          onOpenSession={handleSelectSession}
          onOpenCreateTemplate={() =>
            setWorkflowTemplateSheet({ open: true, template: null })
          }
          onOpenEditTemplate={(template) =>
            setWorkflowTemplateSheet({ open: true, template })
          }
          onOpenStartRun={(templateId) =>
            setWorkflowRunSheet({
              open: true,
              templateId: templateId ?? null,
              attachSessionId: null,
            })
          }
          onOpenAutomationJob={(job) =>
            setAutomationJobSheet({ open: true, job, initialTemplate: null })
          }
          onScheduleTemplate={(template) =>
            setAutomationJobSheet({ open: true, job: null, initialTemplate: template })
          }
          onEnableKeepAwake={() => void handleEnableKeepAwake()}
          onRefresh={handleMetadataUpdated}
        />
      ) : featureRoute.isFeatures ? (
        <FeaturesView
          features={features}
          selectedFeatureId={featureRoute.featureId}
          projects={projects}
          availableModels={availableModels}
          defaultModelId={defaultModelId}
          modelsCatalog={modelsCatalog}
          codingAgentSettings={codingAgentSettings}
          loading={loadingState}
          loadError={globalError}
          onDismissLoadError={() => setGlobalError(null)}
          onBackToInbox={handleBackToInbox}
          onSelectFeature={(fid) => handleNavigateFeatures(fid)}
          onOpenSession={handleSelectSession}
          onFeatureUpserted={handleFeatureUpserted}
          onFeatureDeleted={handleFeatureDeleted}
          onRefresh={handleMetadataUpdated}
        />
      ) : (
        <SessionInbox
          appName={appInfo.name}
          wsStatus={wsStatus}
          sessions={sessions}
          projects={projects}
          labels={labels}
          groups={groups}
          pendingPermissions={pendingPermissions}
          streamingTurns={streamingTurns}
          workflowRuns={workflowRuns}
          unreadCompletedIds={unreadCompletedIds}
          loading={loadingState}
          error={globalError}
          onDismissError={() => setGlobalError(null)}
          onRefresh={() => void loadState()}
          onSelectSession={handleSelectSession}
          onOpenNewSession={handleOpenNewSession}
          activeCloneCount={
            projectCloneJobs.filter((j) => j.status === "cloning").length
          }
          openPrCount={openPrCount}
          extensionsCount={
            extensionsSummary.subagents.length + extensionsSummary.mcpCount
          }
          activeFeatureCount={activeFeatureCount}
          waitingFeatureConfirmCount={waitingFeatureConfirmCount}
          onOpenProjects={() => setProjectsSheetOpen(true)}
          onOpenGit={() => {
            const hash = hashForGit("changes");
            navigateToHash(hash);
            setRoute({ sessionId: null, subagentId: null });
            setWorkflowRoute({ isWorkflows: false, tab: "runs", runId: null });
            setExtRoute({ open: false, tab: "subagents" });
            setFeatureRoute({ isFeatures: false, featureId: null });
            setPrRoute({ open: false, repoId: null, number: null });
            setGitRoute({ open: true, tab: "changes" });
          }}
          onOpenExtensions={() => {
            const hash = hashForExtensions("subagents");
            navigateToHash(hash);
            setWorkflowRoute({ isWorkflows: false, tab: "runs", runId: null });
            setPrRoute({ open: false, repoId: null, number: null });
            setGitRoute({ open: false, tab: "changes" });
            setFeatureRoute({ isFeatures: false, featureId: null });
            setExtRoute({ open: true, tab: "subagents" });
          }}
          onOpenWorkflows={() => handleNavigateWorkflows({ tab: "runs" })}
          onOpenFeatures={() => handleNavigateFeatures(null)}
          onOpenSettings={() => setSettingsOpen(true)}
          unreadNotificationsCount={unreadNotificationsCount}
          onOpenNotifications={handleOpenNotifications}
        />
      )}

      <NotificationCenterSheet
        open={notificationsSheetOpen}
        notifications={notifications}
        unreadCount={unreadNotificationsCount}
        preferences={notificationPreferences}
        loading={notificationsLoading}
        error={notificationsError}
        onClose={() => setNotificationsSheetOpen(false)}
        onMarkRead={handleMarkNotificationRead}
        onMarkAllRead={handleMarkAllNotificationsRead}
        onDelete={handleDeleteNotification}
        onClearAll={handleClearNotifications}
        onOpenSettings={() => setSettingsOpen(true)}
        onOpenNotification={handleOpenNotification}
        onRefresh={refreshNotificationsList}
      />

      <NewSessionSheet
        open={newSessionOpen}
        projects={projects}
        groups={groups}
        availableModels={availableModels}
        defaultModelId={defaultModelId}
        modelsCatalog={modelsCatalog}
        refreshingModels={refreshingModels}
        onRefreshModels={handleRefreshModels}
        extensionsSummary={extensionsSummary}
        presetParentSession={newSessionPreset?.parentSession ?? null}
        initialWorkspacePath={newSessionPreset?.workspacePath}
        initialGroupId={newSessionPreset?.groupId}
        pendingCreateError={pendingCreateError}
        onClearPendingCreateError={() => setPendingCreateError(null)}
        onMarkSubmitting={handleMarkNewSessionSubmitting}
        onClose={() => {
          awaitingCreateKindRef.current = null;
          setNewSessionOpen(false);
          setNewSessionPreset(null);
          setPendingCreateError(null);
        }}
      />

      <SettingsSheet
        open={settingsOpen}
        appInfo={appInfo}
        wsStatus={wsStatus}
        keepAwake={keepAwake}
        remoteIntercept={remoteIntercept}
        autoApprove={autoApprove}
        projects={projects}
        sessions={sessions}
        labels={labels}
        groups={groups}
        gitAccounts={gitAccounts}
        watchedRepos={watchedRepos}
        notificationPreferences={notificationPreferences}
        pushSupported={pushSupported}
        pushSubscribed={pushSubscribed}
        pushBusy={pushBusy}
        pushMessage={pushMessage}
        accessUrls={accessUrls}
        nodeName={nodeName}
        authRequired={authRequired}
        modelsCatalog={modelsCatalog}
        codingAgentSettings={codingAgentSettings}
        agentDiscoveryStatuses={agentDiscoveryStatuses}
        codingAgentQuotas={codingAgentQuotas}
        refreshingModels={refreshingModels}
        refreshingQuotas={refreshingQuotas}
        onRefreshModels={handleRefreshModels}
        onRefreshQuotas={handleRefreshQuotas}
        onCodingAgentSettingsUpdated={(next, statuses) => {
          setCodingAgentSettings(next);
          if (statuses) setAgentDiscoveryStatuses(statuses);
          const userAgy = next.defaultModels?.antigravity?.trim();
          const agyDef = modelsCatalog.antigravity?.find((m) => m.isDefault);
          setDefaultModelId(userAgy || agyDef?.id || null);
        }}
        onNotificationPreferencesUpdated={handleUpdateNotificationPreferences}
        onKeepAwakeUpdated={setKeepAwake}
        onAutoApproveUpdated={(next) =>
          setAutoApprove(normalizeAutoApprove(next))
        }
        onLabelUpserted={handleLabelUpserted}
        onLabelDeleted={handleLabelDeleted}
        onGroupUpserted={handleGroupUpserted}
        onGroupDeleted={handleGroupDeleted}
        onMetadataUpdated={handleMetadataUpdated}
        onToggleRemoteIntercept={handleToggleRemoteIntercept}
        onTogglePush={handleTogglePush}
        onSendTestPush={handleSendTestPush}
        onLogout={handleLogout}
        onClose={() => setSettingsOpen(false)}
      />

      <WorkflowTemplateSheet
        open={workflowTemplateSheet.open}
        initialTemplate={workflowTemplateSheet.template}
        projects={projects}
        sessions={sessions}
        availableModels={availableModels}
        defaultModelId={defaultModelId}
        onSaved={async () => {
          await loadState();
        }}
        onClose={() =>
          setWorkflowTemplateSheet({ open: false, template: null })
        }
      />

      <AutomationJobSheet
        open={automationJobSheet.open}
        job={automationJobSheet.job}
        initialTemplate={automationJobSheet.initialTemplate}
        projects={projects}
        sessions={sessions}
        groups={groups}
        workflowTemplates={workflowTemplates}
        availableModels={availableModels}
        defaultModelId={defaultModelId}
        onSaved={async () => {
          await loadState();
        }}
        onClose={() =>
          setAutomationJobSheet({ open: false, job: null, initialTemplate: null })
        }
      />

      <WorkflowRunSheet
        open={workflowRunSheet.open}
        templates={workflowTemplates}
        runs={workflowRuns}
        projects={projects}
        sessions={sessions}
        availableModels={availableModels}
        defaultModelId={defaultModelId}
        initialTemplateId={workflowRunSheet.templateId}
        initialAttachSessionId={workflowRunSheet.attachSessionId}
        onStarted={async (createdRun) => {
          await loadState();
          handleNavigateWorkflows({ tab: "runs", runId: createdRun.id });
        }}
        onClose={() =>
          setWorkflowRunSheet({
            open: false,
            templateId: null,
            attachSessionId: null,
          })
        }
      />

      <ProjectsSheet
        open={projectsSheetOpen}
        projects={projects}
        hiddenProjects={hiddenProjects}
        defaultWorkspaceDir={defaultWorkspaceDir}
        cloneJobs={projectCloneJobs}
        gitAccounts={gitAccounts}
        editors={editors}
        onEditorsUpdated={setEditors}
        onCloneJobsUpdated={setProjectCloneJobs}
        onMetadataUpdated={handleMetadataUpdated}
        onClose={() => setProjectsSheetOpen(false)}
      />
      <VoiceSettingsModal />
    </div>
    </VoiceRuntimeProvider>
  );
}
