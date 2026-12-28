import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import {
  createGroup,
  createLabel,
  deleteGroup,
  deleteLabel,
  formatApiError,
  renameGroup,
  setAutoApprove,
  setKeepAwake,
  updateLabel,
} from "../api";
import {
  countUnicodeChars,
  getLabelColorClass,
  MAX_GROUP_NAME_CHARS,
  MAX_LABEL_NAME_CHARS,
  normalizeLabelColor,
  sortSessionGroups,
  type AccessEndpoint,
  type AgentDiscoveryStatus,
  type AgentModelCatalog,
  type AppInfo,
  type AutoApproveConfig,
  type AutoApproveScope,
  type CodingAgentQuota,
  type CodingAgentSettings,
  type GitAccountPublic,
  type LabelColor,
  type NotificationPreferences,
  type NotificationPreferencesPatch,
  type Project,
  type Session,
  type SessionGroup,
  type SessionLabel,
  type WatchedRepo,
  type WsConnectionStatus,
} from "../types";
import {
  applyThemePreference,
  loadThemePreference,
  saveThemePreference,
  type ThemePreference,
} from "../lib/theme";
import { CodingAgentsSettingsSection } from "./CodingAgentsSettingsSection";
import { GitSettingsSection } from "./GitSettingsSection";
import { LabelColorPicker } from "./LabelColorPicker";
import { VoiceSettingsPanel } from "./VoiceSettingsPanel";

type NotificationPreferenceKey = Exclude<
  keyof NotificationPreferences,
  "enabled"
>;

interface NotificationToggleSpec {
  key: NotificationPreferenceKey;
  title: string;
  description: string;
}

interface NotificationToggleGroupSpec {
  label: string;
  items: readonly NotificationToggleSpec[];
}

const NOTIFICATION_TOGGLE_GROUPS: readonly NotificationToggleGroupSpec[] = [
  {
    label: "Session",
    items: [
      {
        key: "sessionDone",
        title: "Agent hoàn tất tác vụ",
        description: "Khi agent kết thúc lượt chạy mà không gặp lỗi.",
      },
      {
        key: "sessionError",
        title: "Agent gặp lỗi",
        description: "Khi một lượt chạy dừng lại vì lỗi.",
      },
      {
        key: "sessionPermission",
        title: "Cần duyệt lệnh",
        description: "Khi agent đang chờ bạn duyệt hoặc từ chối lệnh.",
      },
    ],
  },
  {
    label: "Git",
    items: [
      {
        key: "gitNewPr",
        title: "Pull/Merge Request mới",
        description: "Khi có PR/MR mới trong các repo đang theo dõi.",
      },
    ],
  },
  {
    label: "Workflow & Automation",
    items: [
      {
        key: "workflowCheckpoint",
        title: "Workflow chờ duyệt checkpoint",
        description: "Khi workflow tạm dừng tại checkpoint cần bạn xem xét.",
      },
      {
        key: "workflowStatus",
        title: "Workflow hoàn tất hoặc thất bại",
        description: "Khi một lượt chạy workflow kết thúc hoặc gặp lỗi.",
      },
      {
        key: "automationStatus",
        title: "Lịch tự động hoàn tất hoặc thất bại",
        description:
          "Khi một lượt chạy automation theo lịch hoàn tất hoặc gặp lỗi.",
      },
    ],
  },
  {
    label: "Cập nhật ứng dụng",
    items: [
      {
        key: "appUpdate",
        title: "Bản cập nhật ứng dụng",
        description: "Khi có phiên bản Agent Desk mới sẵn sàng cài đặt.",
      },
    ],
  },
];

const NOTIFICATION_PREFERENCE_PATCH_BUILDERS: Record<
  NotificationPreferenceKey,
  (value: boolean) => NotificationPreferencesPatch
> = {
  sessionDone: (value) => ({ sessionDone: value }),
  sessionError: (value) => ({ sessionError: value }),
  sessionPermission: (value) => ({ sessionPermission: value }),
  gitNewPr: (value) => ({ gitNewPr: value }),
  workflowCheckpoint: (value) => ({ workflowCheckpoint: value }),
  workflowStatus: (value) => ({ workflowStatus: value }),
  automationStatus: (value) => ({ automationStatus: value }),
  appUpdate: (value) => ({ appUpdate: value }),
};

interface SettingsSheetProps {
  open: boolean;
  appInfo: AppInfo;
  wsStatus: WsConnectionStatus;
  keepAwake: boolean;
  remoteIntercept: boolean;
  autoApprove: AutoApproveConfig;
  projects: Project[];
  sessions: Session[];
  labels: SessionLabel[];
  groups: SessionGroup[];
  gitAccounts: GitAccountPublic[];
  watchedRepos: WatchedRepo[];
  notificationPreferences: NotificationPreferences;
  pushSupported: boolean;
  pushSubscribed: boolean;
  pushBusy: boolean;
  pushMessage: string | null;
  accessUrls: AccessEndpoint[];
  nodeName?: string;
  authRequired: boolean;
  modelsCatalog?: AgentModelCatalog;
  codingAgentSettings?: CodingAgentSettings;
  agentDiscoveryStatuses?: AgentDiscoveryStatus[];
  codingAgentQuotas?: Record<string, CodingAgentQuota>;
  refreshingModels?: boolean;
  refreshingQuotas?: boolean;
  onRefreshModels?: (agentType?: string) => Promise<void> | void;
  onRefreshQuotas?: (agentType?: string) => Promise<void> | void;
  onCodingAgentSettingsUpdated?: (
    next: CodingAgentSettings,
    statuses?: AgentDiscoveryStatus[]
  ) => void;
  onNotificationPreferencesUpdated: (
    patch: NotificationPreferencesPatch
  ) => Promise<void> | void;
  onKeepAwakeUpdated: (enabled: boolean) => void;
  onAutoApproveUpdated: (config: AutoApproveConfig) => void;
  onLabelUpserted: (label: SessionLabel) => void;
  onLabelDeleted: (labelId: string) => void;
  onGroupUpserted: (group: SessionGroup) => void;
  onGroupDeleted: (groupId: string) => void;
  onMetadataUpdated: () => Promise<void>;
  onToggleRemoteIntercept: () => Promise<void>;
  onTogglePush: () => Promise<void>;
  onSendTestPush: () => Promise<void>;
  onLogout: () => Promise<void>;
  onClose: () => void;
}

function detectIosDevice(): boolean {
  if (typeof navigator === "undefined") return false;
  return (
    /iPad|iPhone|iPod/.test(navigator.userAgent) ||
    (navigator.platform === "MacIntel" && navigator.maxTouchPoints > 1)
  );
}

function detectStandalonePwa(): boolean {
  if (typeof window === "undefined") return false;
  const nav = navigator as Navigator & { standalone?: boolean };
  return (
    Boolean(nav.standalone) ||
    Boolean(window.matchMedia?.("(display-mode: standalone)").matches)
  );
}

function detectBrowserPushCapability(): boolean {
  return (
    typeof window !== "undefined" &&
    "serviceWorker" in navigator &&
    "PushManager" in window &&
    "Notification" in window
  );
}

function wsStatusLabel(status: WsConnectionStatus): string {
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

async function copyText(text: string): Promise<boolean> {
  if (navigator.clipboard && navigator.clipboard.writeText) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      // Fallback below for non-secure HTTP LAN contexts.
    }
  }
  try {
    const el = document.createElement("textarea");
    el.value = text;
    el.setAttribute("readonly", "");
    el.style.position = "fixed";
    el.style.opacity = "0";
    document.body.appendChild(el);
    el.select();
    const ok = document.execCommand("copy");
    document.body.removeChild(el);
    return ok;
  } catch {
    return false;
  }
}

export function SettingsSheet({
  open,
  appInfo,
  wsStatus,
  keepAwake,
  remoteIntercept,
  autoApprove,
  projects,
  sessions,
  labels,
  groups,
  gitAccounts,
  watchedRepos,
  notificationPreferences,
  pushSupported,
  pushSubscribed,
  pushBusy,
  pushMessage,
  accessUrls,
  nodeName,
  authRequired,
  modelsCatalog = {},
  codingAgentSettings = { defaultAgent: "antigravity" },
  agentDiscoveryStatuses = [],
  codingAgentQuotas = {},
  refreshingModels = false,
  refreshingQuotas = false,
  onRefreshModels,
  onRefreshQuotas,
  onCodingAgentSettingsUpdated,
  onNotificationPreferencesUpdated,
  onKeepAwakeUpdated,
  onAutoApproveUpdated,
  onLabelUpserted,
  onLabelDeleted,
  onGroupUpserted,
  onGroupDeleted,
  onMetadataUpdated,
  onToggleRemoteIntercept,
  onTogglePush,
  onSendTestPush,
  onLogout,
  onClose,
}: SettingsSheetProps) {
  const [toggling, setToggling] = useState(false);
  const [togglingIntercept, setTogglingIntercept] = useState(false);
  const [themePref, setThemePref] = useState<ThemePreference>(() => loadThemePreference());
  const [togglingAutoApproveKey, setTogglingAutoApproveKey] = useState<
    string | null
  >(null);
  const [loggingOut, setLoggingOut] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copiedUrl, setCopiedUrl] = useState<string | null>(null);
  const [notificationPrefSaving, setNotificationPrefSaving] = useState(false);
  const [notificationPrefError, setNotificationPrefError] = useState<
    string | null
  >(null);

  const [editingLabelId, setEditingLabelId] = useState<string | null>(null);
  const [labelNameDraft, setLabelNameDraft] = useState("");
  const [labelColorDraft, setLabelColorDraft] = useState<LabelColor | null>(
    null
  );
  const [pendingDeleteLabelId, setPendingDeleteLabelId] = useState<
    string | null
  >(null);
  const [labelBusy, setLabelBusy] = useState(false);
  const [labelError, setLabelError] = useState<string | null>(null);
  const labelComposingRef = useRef(false);

  const [selectedGroupProjectId, setSelectedGroupProjectId] = useState("");
  const [editingGroupId, setEditingGroupId] = useState<string | null>(null);
  const [groupNameDraft, setGroupNameDraft] = useState("");
  const [pendingDeleteGroupId, setPendingDeleteGroupId] = useState<
    string | null
  >(null);
  const [groupBusy, setGroupBusy] = useState(false);
  const [groupError, setGroupError] = useState<string | null>(null);
  const groupComposingRef = useRef(false);
  const wasOpenRef = useRef(false);

  const labelUsageCounts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const sess of sessions) {
      const seen = new Set(sess.labelIds);
      for (const id of seen) {
        counts.set(id, (counts.get(id) ?? 0) + 1);
      }
    }
    return counts;
  }, [sessions]);

  const sortedProjects = useMemo(() => {
    return [...projects].sort(
      (a, b) =>
        a.name.toLowerCase().localeCompare(b.name.toLowerCase()) ||
        a.name.localeCompare(b.name) ||
        a.id.localeCompare(b.id)
    );
  }, [projects]);

  const duplicateProjectNames = useMemo(() => {
    const counts = new Map<string, number>();
    for (const proj of sortedProjects) {
      const key = proj.name.trim().toLowerCase();
      if (!key) continue;
      counts.set(key, (counts.get(key) ?? 0) + 1);
    }
    return new Set(
      Array.from(counts.entries())
        .filter(([, count]) => count > 1)
        .map(([key]) => key)
    );
  }, [sortedProjects]);

  const groupRootCounts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const sess of sessions) {
      if (sess.parentSessionId.trim().length > 0) continue;
      const gid = sess.groupId.trim();
      if (!gid) continue;
      counts.set(gid, (counts.get(gid) ?? 0) + 1);
    }
    return counts;
  }, [sessions]);

  const projectGroups = useMemo(() => {
    if (!selectedGroupProjectId) return [];
    return sortSessionGroups(
      groups.filter((g) => g.projectId === selectedGroupProjectId)
    );
  }, [groups, selectedGroupProjectId]);

  const sortedProjectsRef = useRef(sortedProjects);
  sortedProjectsRef.current = sortedProjects;

  const projectNames = useMemo(() => {
    const map = new Map<string, string>();
    for (const proj of projects) {
      const trimmed = proj.name.trim();
      if (!trimmed) continue;
      const key = trimmed.toLowerCase();
      if (!map.has(key)) {
        map.set(key, trimmed);
      }
    }
    for (const sess of sessions) {
      const trimmed = sess.projectName.trim();
      if (!trimmed) continue;
      const key = trimmed.toLowerCase();
      if (!map.has(key)) {
        map.set(key, trimmed);
      }
    }
    return Array.from(map.values()).sort(
      (a, b) =>
        a.toLowerCase().localeCompare(b.toLowerCase()) || a.localeCompare(b)
    );
  }, [projects, sessions]);

  useEffect(() => {
    const wasOpen = wasOpenRef.current;
    wasOpenRef.current = open;
    if (open && !wasOpen) {
      setError(null);
      setNotificationPrefError(null);
      setLabelError(null);
      setEditingLabelId(null);
      setLabelNameDraft("");
      setLabelColorDraft(null);
      setPendingDeleteLabelId(null);
      labelComposingRef.current = false;

      setGroupError(null);
      setEditingGroupId(null);
      setGroupNameDraft("");
      setPendingDeleteGroupId(null);
      groupComposingRef.current = false;
      setSelectedGroupProjectId((prev) => {
        const list = sortedProjectsRef.current;
        if (prev && list.some((p) => p.id === prev)) return prev;
        return list[0]?.id ?? "";
      });
    }
  }, [open]);

  useEffect(() => {
    if (
      selectedGroupProjectId &&
      !sortedProjects.some((p) => p.id === selectedGroupProjectId)
    ) {
      setSelectedGroupProjectId(sortedProjects[0]?.id ?? "");
      setEditingGroupId(null);
      setGroupNameDraft("");
      setPendingDeleteGroupId(null);
    } else if (!selectedGroupProjectId && sortedProjects.length > 0) {
      setSelectedGroupProjectId(sortedProjects[0].id);
    }
  }, [sortedProjects, selectedGroupProjectId]);

  useEffect(() => {
    if (editingGroupId && !groups.some((g) => g.id === editingGroupId)) {
      setEditingGroupId(null);
      setGroupNameDraft("");
    }
    if (
      pendingDeleteGroupId &&
      !groups.some((g) => g.id === pendingDeleteGroupId)
    ) {
      setPendingDeleteGroupId(null);
    }
  }, [groups, editingGroupId, pendingDeleteGroupId]);

  useEffect(() => {
    if (editingLabelId && !labels.some((l) => l.id === editingLabelId)) {
      setEditingLabelId(null);
      setLabelNameDraft("");
      setLabelColorDraft(null);
    }
    if (
      pendingDeleteLabelId &&
      !labels.some((l) => l.id === pendingDeleteLabelId)
    ) {
      setPendingDeleteLabelId(null);
    }
  }, [labels, editingLabelId, pendingDeleteLabelId]);

  if (!open) return null;

  const isEditingLabel = editingLabelId !== null;
  const labelTrimmed = labelNameDraft.trim();
  const labelCharCount = countUnicodeChars(labelTrimmed);
  const labelTooLong = labelCharCount > MAX_LABEL_NAME_CHARS;

  const resetLabelForm = () => {
    setEditingLabelId(null);
    setLabelNameDraft("");
    setLabelColorDraft(null);
    setLabelError(null);
  };

  const handleStartEditLabel = (label: SessionLabel) => {
    setEditingLabelId(label.id);
    setLabelNameDraft(label.name);
    setLabelColorDraft(normalizeLabelColor(label.color));
    setPendingDeleteLabelId(null);
    setLabelError(null);
  };

  const handleSubmitLabel = async () => {
    if (labelBusy) return;
    const trimmed = labelNameDraft.trim();
    if (!trimmed) {
      setLabelError("Please enter a label name.");
      return;
    }
    if (countUnicodeChars(trimmed) > MAX_LABEL_NAME_CHARS) {
      setLabelError(`Label name must be at most ${MAX_LABEL_NAME_CHARS} characters.`);
      return;
    }

    setLabelBusy(true);
    setLabelError(null);
    try {
      if (editingLabelId) {
        const updated = await updateLabel(editingLabelId, {
          name: trimmed,
          color: labelColorDraft ?? "slate",
        });
        onLabelUpserted(updated);
      } else {
        const created = await createLabel({
          name: trimmed,
          color: labelColorDraft ?? undefined,
        });
        onLabelUpserted(created);
      }
      resetLabelForm();
      await onMetadataUpdated();
    } catch (err) {
      setLabelError(
        formatApiError(
          err,
          editingLabelId ? "Unable to update label." : "Unable to create label."
        )
      );
    } finally {
      setLabelBusy(false);
    }
  };

  const handleConfirmDeleteLabel = async (labelId: string) => {
    if (labelBusy) return;
    setLabelBusy(true);
    setLabelError(null);
    try {
      await deleteLabel(labelId);
      onLabelDeleted(labelId);
      if (editingLabelId === labelId) {
        resetLabelForm();
      }
      setPendingDeleteLabelId(null);
      await onMetadataUpdated();
    } catch (err) {
      setLabelError(formatApiError(err, "Unable to delete label."));
    } finally {
      setLabelBusy(false);
    }
  };

  const handleLabelInputKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key !== "Enter") return;
    if (
      e.nativeEvent.isComposing ||
      e.keyCode === 229 ||
      labelComposingRef.current
    ) {
      return;
    }
    e.preventDefault();
    void handleSubmitLabel();
  };

  const isEditingGroup = editingGroupId !== null;
  const groupTrimmed = groupNameDraft.trim();
  const groupCharCount = countUnicodeChars(groupTrimmed);
  const groupTooLong = groupCharCount > MAX_GROUP_NAME_CHARS;

  const resetGroupForm = () => {
    setEditingGroupId(null);
    setGroupNameDraft("");
    setGroupError(null);
  };

  const handleSelectGroupProject = (projectId: string) => {
    setSelectedGroupProjectId(projectId);
    setEditingGroupId(null);
    setGroupNameDraft("");
    setPendingDeleteGroupId(null);
    setGroupError(null);
  };

  const handleStartEditGroup = (group: SessionGroup) => {
    setEditingGroupId(group.id);
    setGroupNameDraft(group.name);
    setPendingDeleteGroupId(null);
    setGroupError(null);
  };

  const handleSubmitGroup = async () => {
    if (groupBusy || !selectedGroupProjectId) return;
    const trimmed = groupNameDraft.trim();
    if (!trimmed) {
      setGroupError("Please enter a group name.");
      return;
    }
    if (countUnicodeChars(trimmed) > MAX_GROUP_NAME_CHARS) {
      setGroupError(`Group name must be at most ${MAX_GROUP_NAME_CHARS} characters.`);
      return;
    }

    setGroupBusy(true);
    setGroupError(null);
    try {
      if (editingGroupId) {
        const updated = await renameGroup(editingGroupId, trimmed);
        onGroupUpserted(updated);
      } else {
        const created = await createGroup({
          projectId: selectedGroupProjectId,
          name: trimmed,
        });
        onGroupUpserted(created);
      }
      resetGroupForm();
      await onMetadataUpdated();
    } catch (err) {
      setGroupError(
        formatApiError(
          err,
          editingGroupId ? "Unable to rename group." : "Unable to create group."
        )
      );
    } finally {
      setGroupBusy(false);
    }
  };

  const handleConfirmDeleteGroup = async (groupId: string) => {
    if (groupBusy) return;
    setGroupBusy(true);
    setGroupError(null);
    try {
      await deleteGroup(groupId);
      onGroupDeleted(groupId);
      if (editingGroupId === groupId) {
        resetGroupForm();
      }
      setPendingDeleteGroupId(null);
      await onMetadataUpdated();
    } catch (err) {
      setGroupError(formatApiError(err, "Unable to delete group."));
    } finally {
      setGroupBusy(false);
    }
  };

  const handleGroupInputKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key !== "Enter") return;
    if (
      e.nativeEvent.isComposing ||
      e.keyCode === 229 ||
      groupComposingRef.current
    ) {
      return;
    }
    e.preventDefault();
    void handleSubmitGroup();
  };

  const isIos = detectIosDevice();
  const isStandalone = detectStandalonePwa();
  const browserPushCapable = detectBrowserPushCapability();
  const isSecureContext =
    typeof window !== "undefined" && window.isSecureContext;
  const needsIosInstall = isIos && (!isStandalone || !browserPushCapable);

  const handleToggleKeepAwake = async () => {
    if (toggling) return;
    setToggling(true);
    setError(null);
    try {
      const res = await setKeepAwake(!keepAwake);
      onKeepAwakeUpdated(res.keepAwake);
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Unable to update Keep-Awake."
      );
    } finally {
      setToggling(false);
    }
  };

  const handleToggleRemoteIntercept = async () => {
    if (togglingIntercept) return;
    setTogglingIntercept(true);
    setError(null);
    try {
      await onToggleRemoteIntercept();
    } catch (err) {
      setError(
        err instanceof Error
          ? err.message
          : "Unable to update Remote Intercept."
      );
    } finally {
      setTogglingIntercept(false);
    }
  };

  const handleToggleNotificationPreference = async (
    patch: NotificationPreferencesPatch
  ) => {
    if (notificationPrefSaving) return;
    setNotificationPrefSaving(true);
    setNotificationPrefError(null);
    try {
      await onNotificationPreferencesUpdated(patch);
    } catch (err) {
      setNotificationPrefError(
        err instanceof Error && err.message.trim().length > 0
          ? err.message
          : "Không thể lưu cài đặt thông báo."
      );
    } finally {
      setNotificationPrefSaving(false);
    }
  };

  const handleToggleAutoApprove = async (
    scope: AutoApproveScope,
    enabled: boolean,
    target?: string
  ) => {
    if (togglingAutoApproveKey !== null) return;
    const opKey = scope === "global" ? "__global__" : `${scope}:${target ?? ""}`;
    setTogglingAutoApproveKey(opKey);
    setError(null);
    try {
      const res = await setAutoApprove(scope, enabled, target);
      onAutoApproveUpdated(res.autoApprove);
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Unable to update Auto-Approve."
      );
    } finally {
      setTogglingAutoApproveKey(null);
    }
  };

  const handleCopy = async (url: string) => {
    const ok = await copyText(url);
    if (ok) {
      setCopiedUrl(url);
      window.setTimeout(() => {
        setCopiedUrl((cur) => (cur === url ? null : cur));
      }, 1800);
    }
  };

  const handleLogout = async () => {
    if (loggingOut) return;
    setLoggingOut(true);
    setError(null);
    try {
      await onLogout();
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Unable to log out.");
    } finally {
      setLoggingOut(false);
    }
  };

  return (
    <div
      className="sheet-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="sheet" role="dialog" aria-label="Settings">
        <div className="sheet-handle" />
        <div className="sheet-header">
          <h3 className="sheet-title">Settings</h3>
          <button
            type="button"
            className="icon-btn"
            aria-label="Close"
            onClick={onClose}
          >
            ×
          </button>
        </div>

        <div className="sheet-body">
          {error && (
            <div className="banner banner--error" style={{ margin: 0 }}>
              <span>{error}</span>
            </div>
          )}

          <div className="setting-card">
            <div className="option-main">
              <span className="option-name">Appearance</span>
              <span className="option-desc">
                Choose Light, Dark, or match your system preference.
              </span>
            </div>
            <div className="theme-segmented" role="radiogroup" aria-label="Choose theme">
              {(
                [
                  ["system", "System"],
                  ["dark", "Dark"],
                  ["light", "Light"],
                ] as const
              ).map(([value, label]) => (
                <button
                  key={value}
                  type="button"
                  role="radio"
                  aria-checked={themePref === value}
                  className={`theme-segmented__btn${
                    themePref === value ? " is-active" : ""
                  }`}
                  onClick={() => {
                    setThemePref(value);
                    saveThemePreference(value);
                    applyThemePreference(value);
                  }}
                >
                  {label}
                </button>
              ))}
            </div>
          </div>

          <div className="setting-card">
            <div className="option-main">
              <span className="option-name">Keep Mac Awake</span>
              <span className="option-desc">
                Prevents your Mac from sleeping while running agents remotely (caffeinate).
              </span>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={keepAwake}
              aria-label="Toggle Keep Mac Awake"
              className={`toggle-switch ${keepAwake ? "toggle-switch--on" : ""}`}
              disabled={toggling}
              onClick={() => void handleToggleKeepAwake()}
            >
              <span className="toggle-knob" />
            </button>
          </div>

          <div className="setting-card">
            <div className="option-main">
              <span className="option-name">
                Remote Intercept
              </span>
              <span className="option-desc">
                Forward approval prompts from Antigravity IDE to your phone.
              </span>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={remoteIntercept}
              aria-label="Toggle Remote Intercept"
              className={`toggle-switch ${remoteIntercept ? "toggle-switch--on" : ""}`}
              disabled={togglingIntercept}
              onClick={() => void handleToggleRemoteIntercept()}
            >
              <span className="toggle-knob" />
            </button>
          </div>

          <div className="setting-card setting-card--stack">
            <div className="setting-card-head">
              <div className="option-main">
                <span className="option-name">Auto-Approve</span>
                <span className="option-desc">
                  Automatically approve tool calls and pick the recommended option for
                  ask_question.
                </span>
              </div>
            </div>

            <div className="setting-subrow">
              <div className="option-main">
                <span className="option-name">Global</span>
                <span className="option-desc">
                  Applies to all projects and sessions.
                </span>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={autoApprove.global}
                aria-label="Toggle Global Auto-Approve"
                className={`toggle-switch ${
                  autoApprove.global ? "toggle-switch--on" : ""
                }`}
                disabled={togglingAutoApproveKey !== null}
                onClick={() =>
                  void handleToggleAutoApprove("global", !autoApprove.global)
                }
              >
                <span className="toggle-knob" />
              </button>
            </div>

            <div className="setting-sublist">
              <span className="field-label">By project</span>
              {projectNames.length === 0 ? (
                <p className="empty-state-desc">
                  No projects in workspace yet.
                </p>
              ) : (
                projectNames.map((name) => {
                  const active = Boolean(
                    autoApprove.projects[name.trim().toLowerCase()]
                  );
                  return (
                    <div
                      key={name.trim().toLowerCase()}
                      className="setting-subrow"
                    >
                      <div className="option-main">
                        <span className="option-name">{name}</span>
                        {!active && autoApprove.global && (
                          <span className="option-desc">
                            Enabled via Global
                          </span>
                        )}
                      </div>
                      <button
                        type="button"
                        role="switch"
                        aria-checked={active}
                        aria-label={`Toggle Auto-Approve for project ${name}`}
                        className={`toggle-switch ${
                          active ? "toggle-switch--on" : ""
                        }`}
                        disabled={togglingAutoApproveKey !== null}
                        onClick={() =>
                          void handleToggleAutoApprove(
                            "project",
                            !active,
                            name
                          )
                        }
                      >
                        <span className="toggle-knob" />
                      </button>
                    </div>
                  );
                })
              )}
            </div>
          </div>

          <div className="setting-card setting-card--stack">
            <div className="setting-card-head">
              <div className="option-main">
                <span className="option-name">Labels</span>
                <span className="option-desc">
                  Create, rename, recolor, or delete labels shared across Desktop and
                  Mobile.
                </span>
              </div>
              <span className="project-tag">{labels.length} labels</span>
            </div>

            {labelError && (
              <div className="banner banner--error" style={{ margin: 0 }} role="alert">
                <span>{labelError}</span>
                <button
                  type="button"
                  className="banner-dismiss"
                  aria-label="Dismiss label error"
                  onClick={() => setLabelError(null)}
                >
                  ×
                </button>
              </div>
            )}

            <div className="label-manager-form">
              <div className="action-section-head">
                <span className="field-label">
                  {isEditingLabel ? "Edit label" : "New label"}
                </span>
                <span
                  className={`char-counter ${
                    labelTooLong ? "char-counter--error" : ""
                  }`}
                >
                  {labelCharCount}/{MAX_LABEL_NAME_CHARS}
                </span>
              </div>
              <input
                type="text"
                className="text-input"
                placeholder="Label name (max 32 characters)..."
                value={labelNameDraft}
                disabled={labelBusy}
                onCompositionStart={() => {
                  labelComposingRef.current = true;
                }}
                onCompositionEnd={() => {
                  labelComposingRef.current = false;
                }}
                onBlur={() => {
                  labelComposingRef.current = false;
                }}
                onKeyDown={handleLabelInputKeyDown}
                onChange={(e) => setLabelNameDraft(e.target.value)}
                aria-label="Label name"
              />
              <LabelColorPicker
                value={labelColorDraft}
                allowAuto={!isEditingLabel}
                disabled={labelBusy}
                onChange={setLabelColorDraft}
              />
              <div className="action-btn-row">
                <button
                  type="button"
                  className="btn btn--primary"
                  disabled={
                    labelBusy || labelTrimmed.length === 0 || labelTooLong
                  }
                  onClick={() => void handleSubmitLabel()}
                >
                  {labelBusy
                    ? "Saving..."
                    : isEditingLabel
                      ? "Save changes"
                      : "Create label"}
                </button>
                {isEditingLabel && (
                  <button
                    type="button"
                    className="btn"
                    disabled={labelBusy}
                    onClick={resetLabelForm}
                  >
                    Cancel edit
                  </button>
                )}
              </div>
            </div>

            <div className="setting-sublist">
              {labels.length === 0 ? (
                <p className="empty-state-desc">No labels yet.</p>
              ) : (
                labels.map((label) => {
                  const usageCount = labelUsageCounts.get(label.id) ?? 0;
                  const confirmingDelete = pendingDeleteLabelId === label.id;
                  const isBeingEdited = editingLabelId === label.id;

                  return (
                    <div
                      key={label.id}
                      className={`label-manager-row ${
                        isBeingEdited ? "label-manager-row--editing" : ""
                      }`}
                    >
                      <div className="label-manager-info">
                        <span
                          className={`label-chip ${getLabelColorClass(label.color)}`}
                        >
                          <span className="label-dot" aria-hidden="true" />
                          <span className="label-chip-text">{label.name}</span>
                        </span>
                        <span className="label-usage-pill">
                          {usageCount} sessions
                        </span>
                      </div>

                      <div className="label-manager-actions">
                        {confirmingDelete ? (
                          <>
                            <button
                              type="button"
                              className="btn btn--danger"
                              disabled={labelBusy}
                              onClick={() =>
                                void handleConfirmDeleteLabel(label.id)
                              }
                            >
                              Confirm delete
                            </button>
                            <button
                              type="button"
                              className="btn"
                              disabled={labelBusy}
                              onClick={() => setPendingDeleteLabelId(null)}
                            >
                              Cancel
                            </button>
                          </>
                        ) : (
                          <>
                            <button
                              type="button"
                              className="btn"
                              disabled={labelBusy}
                              onClick={() => handleStartEditLabel(label)}
                            >
                              Edit
                            </button>
                            <button
                              type="button"
                              className="btn btn--danger"
                              disabled={labelBusy}
                              onClick={() => {
                                setLabelError(null);
                                setPendingDeleteLabelId(label.id);
                              }}
                            >
                              Delete
                            </button>
                          </>
                        )}
                      </div>
                    </div>
                  );
                })
              )}
            </div>
          </div>

          <div className="setting-card setting-card--stack">
            <div className="setting-card-head">
              <div className="option-main">
                <span className="option-name">Groups</span>
                <span className="option-desc">
                  Create, rename, or delete session groups per project (deleting a group
                  only unlinks sessions without deleting them).
                </span>
              </div>
              <span className="project-tag">{projectGroups.length} groups</span>
            </div>

            {groupError && (
              <div className="banner banner--error" style={{ margin: 0 }} role="alert">
                <span>{groupError}</span>
                <button
                  type="button"
                  className="banner-dismiss"
                  aria-label="Dismiss group error"
                  onClick={() => setGroupError(null)}
                >
                  ×
                </button>
              </div>
            )}

            {sortedProjects.length === 0 ? (
              <p className="empty-state-desc">
                No projects in workspace yet to create groups.
              </p>
            ) : (
              <>
                <div className="field-group">
                  <label className="field-label" htmlFor="settings-group-project">
                    Project
                  </label>
                  <select
                    id="settings-group-project"
                    className="select-input"
                    value={selectedGroupProjectId}
                    disabled={groupBusy}
                    onChange={(e) => handleSelectGroupProject(e.target.value)}
                  >
                    {sortedProjects.map((proj) => {
                      const hasDup = duplicateProjectNames.has(
                        proj.name.trim().toLowerCase()
                      );
                      const label = hasDup
                        ? `${proj.name || proj.path} (${proj.path})`
                        : proj.name || proj.path;
                      return (
                        <option key={proj.id} value={proj.id}>
                          {label}
                        </option>
                      );
                    })}
                  </select>
                </div>

                <div className="label-manager-form">
                  <div className="action-section-head">
                    <span className="field-label">
                      {isEditingGroup ? "Rename group" : "New group"}
                    </span>
                    <span
                      className={`char-counter ${
                        groupTooLong ? "char-counter--error" : ""
                      }`}
                    >
                      {groupCharCount}/{MAX_GROUP_NAME_CHARS}
                    </span>
                  </div>
                  <input
                    type="text"
                    className="text-input"
                    placeholder="Group name (max 48 characters)..."
                    value={groupNameDraft}
                    disabled={groupBusy || !selectedGroupProjectId}
                    onCompositionStart={() => {
                      groupComposingRef.current = true;
                    }}
                    onCompositionEnd={() => {
                      groupComposingRef.current = false;
                    }}
                    onBlur={() => {
                      groupComposingRef.current = false;
                    }}
                    onKeyDown={handleGroupInputKeyDown}
                    onChange={(e) => setGroupNameDraft(e.target.value)}
                    aria-label="Group name"
                  />
                  <div className="action-btn-row">
                    <button
                      type="button"
                      className="btn btn--primary"
                      disabled={
                        groupBusy ||
                        !selectedGroupProjectId ||
                        groupTrimmed.length === 0 ||
                        groupTooLong
                      }
                      onClick={() => void handleSubmitGroup()}
                    >
                      {groupBusy
                        ? "Saving..."
                        : isEditingGroup
                          ? "Save group name"
                          : "Create group"}
                    </button>
                    {isEditingGroup && (
                      <button
                        type="button"
                        className="btn"
                        disabled={groupBusy}
                        onClick={resetGroupForm}
                      >
                        Cancel edit
                      </button>
                    )}
                  </div>
                </div>

                <div className="setting-sublist">
                  {projectGroups.length === 0 ? (
                    <p className="empty-state-desc">
                      No groups in this project yet.
                    </p>
                  ) : (
                    projectGroups.map((group) => {
                      const rootCount = groupRootCounts.get(group.id) ?? 0;
                      const confirmingDelete =
                        pendingDeleteGroupId === group.id;
                      const isBeingEdited = editingGroupId === group.id;

                      return (
                        <div
                          key={group.id}
                          className={`label-manager-row ${
                            isBeingEdited ? "label-manager-row--editing" : ""
                          }`}
                        >
                          <div className="label-manager-info">
                            <span className="group-tag">
                              <span aria-hidden="true">◈</span>
                              <span className="label-chip-text">{group.name}</span>
                            </span>
                            <span className="label-usage-pill">
                              {rootCount} root sessions
                            </span>
                          </div>

                          <div className="label-manager-actions">
                            {confirmingDelete ? (
                              <>
                                <button
                                  type="button"
                                  className="btn btn--danger"
                                  disabled={groupBusy}
                                  onClick={() =>
                                    void handleConfirmDeleteGroup(group.id)
                                  }
                                >
                                  Confirm delete
                                </button>
                                <button
                                  type="button"
                                  className="btn"
                                  disabled={groupBusy}
                                  onClick={() => setPendingDeleteGroupId(null)}
                                >
                                  Cancel
                                </button>
                              </>
                            ) : (
                              <>
                                <button
                                  type="button"
                                  className="btn"
                                  disabled={groupBusy}
                                  onClick={() => handleStartEditGroup(group)}
                                >
                                  Edit
                                </button>
                                <button
                                  type="button"
                                  className="btn btn--danger"
                                  disabled={groupBusy}
                                  onClick={() => {
                                    setGroupError(null);
                                    setPendingDeleteGroupId(group.id);
                                  }}
                                >
                                  Delete
                                </button>
                              </>
                            )}
                          </div>
                        </div>
                      );
                    })
                  )}
                </div>
              </>
            )}
          </div>

          <div className="field-group">
            <span className="field-label">
              Level 1 · Event notifications (synced with Desktop)
            </span>
            <div className="setting-card setting-card--stack notif-pref-card">
              <div className="setting-subrow notif-pref-master">
                <div className="option-main">
                  <span className="option-name">Enable notifications</span>
                  <span className="option-desc">
                    Turn all event notifications on or off across every device.
                    When disabled, the categories below are paused.
                  </span>
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-checked={notificationPreferences.enabled}
                  aria-label="Bật tắt thông báo"
                  className={`toggle-switch ${
                    notificationPreferences.enabled ? "toggle-switch--on" : ""
                  }`}
                  disabled={notificationPrefSaving}
                  onClick={() =>
                    void handleToggleNotificationPreference({
                      enabled: !notificationPreferences.enabled,
                    })
                  }
                >
                  <span className="toggle-knob" />
                </button>
              </div>

              {notificationPrefError && (
                <div
                  className="banner banner--error notif-pref-error"
                  role="alert"
                >
                  <span>{notificationPrefError}</span>
                </div>
              )}

              <div className="notif-pref-groups">
                {NOTIFICATION_TOGGLE_GROUPS.map((group) => (
                  <div key={group.label} className="notif-pref-group">
                    <span className="notif-pref-group-title">
                      {group.label}
                    </span>
                    <div className="setting-sublist notif-pref-sublist">
                      {group.items.map((item) => {
                        const checked = notificationPreferences[item.key];
                        const disabled =
                          notificationPrefSaving ||
                          !notificationPreferences.enabled;
                        return (
                          <div
                            key={item.key}
                            className={`setting-subrow notif-pref-row${
                              disabled ? " notif-pref-row--disabled" : ""
                            }`}
                          >
                            <div className="option-main">
                              <span className="option-name">{item.title}</span>
                              <span className="option-desc">
                                {item.description}
                              </span>
                            </div>
                            <button
                              type="button"
                              role="switch"
                              aria-checked={checked}
                              aria-label={`Bật tắt ${item.title}`}
                              className={`toggle-switch ${
                                checked ? "toggle-switch--on" : ""
                              }`}
                              disabled={disabled}
                              onClick={() =>
                                void handleToggleNotificationPreference(
                                  NOTIFICATION_PREFERENCE_PATCH_BUILDERS[
                                    item.key
                                  ](!checked)
                                )
                              }
                            >
                              <span className="toggle-knob" />
                            </button>
                          </div>
                        );
                      })}
                    </div>
                  </div>
                ))}
              </div>
            </div>
          </div>

          <div className="field-group">
            <span className="field-label">
              Level 2 · Push notifications on this device (Web Push)
            </span>
            <div className="setting-card setting-card--stack">
              <div className="setting-card-head">
                <div className="option-main">
                  <span className="option-name">
                    Push Notifications (Web Push)
                  </span>
                  <span className="option-desc">
                    Receive alerts when an agent awaits approval, finishes, or
                    errors, even when your screen is off.
                  </span>
                </div>
                <span
                  className={`status-pill ${
                    pushSubscribed ? "status-pill--running" : "status-pill--idle"
                  }`}
                >
                  <span className="status-dot" />
                  {pushSubscribed ? "On" : "Off"}
                </span>
              </div>

              {!pushSupported ? (
                <p className="setting-hint">
                  Push notifications are not enabled on this server yet.
                </p>
              ) : needsIosInstall ? (
                <p className="setting-hint setting-hint--warn">
                  On iPhone/iPad: tap Share → Add to Home Screen to enable push
                  notifications.
                </p>
              ) : !browserPushCapable ? (
                <p className="setting-hint setting-hint--warn">
                  {!isSecureContext
                    ? "An HTTPS connection (or localhost) is required to enable push notifications."
                    : "This browser does not support the Web Push API."}
                </p>
              ) : (
                <div className="setting-actions">
                  <button
                    type="button"
                    className={`btn btn--sm ${pushSubscribed ? "" : "btn--primary"}`}
                    disabled={pushBusy}
                    onClick={() => void onTogglePush()}
                  >
                    {pushBusy
                      ? "Processing..."
                      : pushSubscribed
                        ? "Disable push notifications"
                        : "Enable push notifications"}
                  </button>
                  {pushSubscribed && (
                    <button
                      type="button"
                      className="btn btn--sm"
                      disabled={pushBusy}
                      onClick={() => void onSendTestPush()}
                    >
                      Send test notification
                    </button>
                  )}
                </div>
              )}

              {pushMessage && (
                <p className="setting-feedback" role="status">
                  {pushMessage}
                </p>
              )}
            </div>
          </div>

          <div className="field-group">
            <span className="field-label">Voice control</span>
            <VoiceSettingsPanel standalone />
          </div>

          {onRefreshModels && onCodingAgentSettingsUpdated && (
            <CodingAgentsSettingsSection
              modelsCatalog={modelsCatalog}
              settings={codingAgentSettings}
              statuses={agentDiscoveryStatuses}
              quotas={codingAgentQuotas}
              refreshingModels={refreshingModels}
              refreshingQuotas={refreshingQuotas}
              onRefreshModels={onRefreshModels}
              onRefreshQuotas={onRefreshQuotas}
              onSettingsUpdated={onCodingAgentSettingsUpdated}
            />
          )}

          <GitSettingsSection
            accounts={gitAccounts}
            watchedRepos={watchedRepos}
            onChanged={onMetadataUpdated}
          />

          <div className="field-group">
            <span className="field-label">Mobile access URLs</span>
            {accessUrls.length === 0 ? (
              <p className="empty-state-desc">Detecting network addresses...</p>
            ) : (
              <div className="option-list">
                {accessUrls.map((ep) => (
                  <div key={`${ep.kind}:${ep.url}`} className="url-row">
                    <div className="url-meta">
                      <span className="url-kind">{ep.label}</span>
                      <span className="url-value">{ep.url}</span>
                    </div>
                    <button
                      type="button"
                      className="btn btn--sm"
                      onClick={() => void handleCopy(ep.url)}
                    >
                      {copiedUrl === ep.url ? "Copied" : "Copy"}
                    </button>
                  </div>
                ))}
              </div>
            )}
          </div>

          <div className="setting-card">
            <div className="option-main">
              <span className="option-name">
                {nodeName ? `${nodeName} · ` : ""}
                {appInfo.name} v{appInfo.version}
              </span>
              <span className="option-desc">
                WebSocket: {wsStatusLabel(wsStatus)}
              </span>
            </div>
            <span className={`ws-dot ws-dot--${wsStatus}`} />
          </div>

          {authRequired && (
            <button
              type="button"
              className="btn btn--danger"
              disabled={loggingOut}
              onClick={() => void handleLogout()}
            >
              {loggingOut ? "Signing out..." : "Sign out PIN"}
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
