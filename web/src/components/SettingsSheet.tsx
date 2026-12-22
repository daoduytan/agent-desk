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
      return "Đã kết nối";
    case "reconnecting":
      return "Đang kết nối lại...";
    case "connecting":
      return "Đang kết nối...";
    case "disconnected":
      return "Mất kết nối";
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
      setLabelError("Vui lòng nhập tên nhãn.");
      return;
    }
    if (countUnicodeChars(trimmed) > MAX_LABEL_NAME_CHARS) {
      setLabelError(`Tên nhãn tối đa ${MAX_LABEL_NAME_CHARS} ký tự.`);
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
          editingLabelId ? "Không thể cập nhật nhãn." : "Không thể tạo nhãn."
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
      setLabelError(formatApiError(err, "Không thể xóa nhãn."));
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
      setGroupError("Vui lòng nhập tên nhóm.");
      return;
    }
    if (countUnicodeChars(trimmed) > MAX_GROUP_NAME_CHARS) {
      setGroupError(`Tên nhóm tối đa ${MAX_GROUP_NAME_CHARS} ký tự.`);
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
          editingGroupId ? "Không thể đổi tên nhóm." : "Không thể tạo nhóm."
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
      setGroupError(formatApiError(err, "Không thể xóa nhóm."));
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
        err instanceof Error ? err.message : "Không thể thay đổi Keep-Awake."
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
          : "Không thể thay đổi Chặn duyệt từ xa."
      );
    } finally {
      setTogglingIntercept(false);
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
        err instanceof Error ? err.message : "Không thể cập nhật Tự duyệt."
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
      setError(err instanceof Error ? err.message : "Không thể đăng xuất.");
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
      <div className="sheet" role="dialog" aria-label="Cài đặt">
        <div className="sheet-handle" />
        <div className="sheet-header">
          <h3 className="sheet-title">Cài đặt</h3>
          <button
            type="button"
            className="icon-btn"
            aria-label="Đóng"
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
              <span className="option-name">Giao diện</span>
              <span className="option-desc">
                Chọn chế độ Sáng, Tối hoặc tự động theo hệ thống.
              </span>
            </div>
            <div className="theme-segmented" role="radiogroup" aria-label="Chọn giao diện">
              {(
                [
                  ["system", "Hệ thống"],
                  ["dark", "Tối"],
                  ["light", "Sáng"],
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
              <span className="option-name">Giữ thức Mac (Keep-Awake)</span>
              <span className="option-desc">
                Ngăn máy Mac tự ngủ khi đang chạy agent từ xa (caffeinate).
              </span>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={keepAwake}
              aria-label="Bật tắt Giữ thức Mac"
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
                Chặn duyệt từ xa (Remote Intercept)
              </span>
              <span className="option-desc">
                Chuyển lệnh cần duyệt từ Antigravity IDE sang điện thoại.
              </span>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={remoteIntercept}
              aria-label="Bật tắt Chặn duyệt từ xa"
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
                <span className="option-name">Tự duyệt (Auto-Approve)</span>
                <span className="option-desc">
                  Tự động duyệt lệnh tool và chọn phương án (Recommended) cho
                  ask_question.
                </span>
              </div>
            </div>

            <div className="setting-subrow">
              <div className="option-main">
                <span className="option-name">Toàn cục</span>
                <span className="option-desc">
                  Áp dụng cho mọi dự án và phiên làm việc.
                </span>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={autoApprove.global}
                aria-label="Bật tắt Tự duyệt Toàn cục"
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
              <span className="field-label">Theo dự án</span>
              {projectNames.length === 0 ? (
                <p className="empty-state-desc">
                  Chưa có dự án nào trong workspace.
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
                            Đang bật theo Toàn cục
                          </span>
                        )}
                      </div>
                      <button
                        type="button"
                        role="switch"
                        aria-checked={active}
                        aria-label={`Bật tắt Tự duyệt dự án ${name}`}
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
                <span className="option-name">Quản lý Nhãn</span>
                <span className="option-desc">
                  Tạo, đổi tên/màu hoặc xóa nhãn dùng chung giữa Desktop và
                  Mobile.
                </span>
              </div>
              <span className="project-tag">{labels.length} nhãn</span>
            </div>

            {labelError && (
              <div className="banner banner--error" style={{ margin: 0 }} role="alert">
                <span>{labelError}</span>
                <button
                  type="button"
                  className="banner-dismiss"
                  aria-label="Đóng thông báo lỗi nhãn"
                  onClick={() => setLabelError(null)}
                >
                  ×
                </button>
              </div>
            )}

            <div className="label-manager-form">
              <div className="action-section-head">
                <span className="field-label">
                  {isEditingLabel ? "Chỉnh sửa nhãn" : "Tạo nhãn mới"}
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
                placeholder="Tên nhãn (tối đa 32 ký tự)..."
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
                aria-label="Tên nhãn"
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
                    ? "Đang lưu..."
                    : isEditingLabel
                      ? "Lưu thay đổi"
                      : "Tạo nhãn"}
                </button>
                {isEditingLabel && (
                  <button
                    type="button"
                    className="btn"
                    disabled={labelBusy}
                    onClick={resetLabelForm}
                  >
                    Hủy sửa
                  </button>
                )}
              </div>
            </div>

            <div className="setting-sublist">
              {labels.length === 0 ? (
                <p className="empty-state-desc">Chưa có nhãn nào.</p>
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
                          {usageCount} phiên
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
                              Xác nhận xóa
                            </button>
                            <button
                              type="button"
                              className="btn"
                              disabled={labelBusy}
                              onClick={() => setPendingDeleteLabelId(null)}
                            >
                              Hủy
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
                              Sửa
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
                              Xóa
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
                <span className="option-name">Quản lý Nhóm</span>
                <span className="option-desc">
                  Tạo, đổi tên hoặc xóa nhóm phiên theo từng dự án (xóa nhóm chỉ
                  gỡ liên kết, không xóa phiên).
                </span>
              </div>
              <span className="project-tag">{projectGroups.length} nhóm</span>
            </div>

            {groupError && (
              <div className="banner banner--error" style={{ margin: 0 }} role="alert">
                <span>{groupError}</span>
                <button
                  type="button"
                  className="banner-dismiss"
                  aria-label="Đóng thông báo lỗi nhóm"
                  onClick={() => setGroupError(null)}
                >
                  ×
                </button>
              </div>
            )}

            {sortedProjects.length === 0 ? (
              <p className="empty-state-desc">
                Chưa có dự án nào trong workspace để tạo nhóm.
              </p>
            ) : (
              <>
                <div className="field-group">
                  <label className="field-label" htmlFor="settings-group-project">
                    Dự án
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
                      {isEditingGroup ? "Đổi tên nhóm" : "Tạo nhóm mới"}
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
                    placeholder="Tên nhóm (tối đa 48 ký tự)..."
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
                    aria-label="Tên nhóm"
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
                        ? "Đang lưu..."
                        : isEditingGroup
                          ? "Lưu tên nhóm"
                          : "Tạo nhóm"}
                    </button>
                    {isEditingGroup && (
                      <button
                        type="button"
                        className="btn"
                        disabled={groupBusy}
                        onClick={resetGroupForm}
                      >
                        Hủy sửa
                      </button>
                    )}
                  </div>
                </div>

                <div className="setting-sublist">
                  {projectGroups.length === 0 ? (
                    <p className="empty-state-desc">
                      Dự án này chưa có nhóm nào.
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
                              {rootCount} phiên gốc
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
                                  Xác nhận xóa
                                </button>
                                <button
                                  type="button"
                                  className="btn"
                                  disabled={groupBusy}
                                  onClick={() => setPendingDeleteGroupId(null)}
                                >
                                  Hủy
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
                                  Sửa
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
                                  Xóa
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

          <div className="setting-card setting-card--stack">
            <div className="setting-card-head">
              <div className="option-main">
                <span className="option-name">Thông báo đẩy (Web Push)</span>
                <span className="option-desc">
                  Nhận thông báo khi agent chờ duyệt lệnh, hoàn tất hoặc gặp lỗi
                  ngay cả khi tắt màn hình.
                </span>
              </div>
              <span
                className={`status-pill ${
                  pushSubscribed ? "status-pill--running" : "status-pill--idle"
                }`}
              >
                <span className="status-dot" />
                {pushSubscribed ? "Đang bật" : "Đang tắt"}
              </span>
            </div>

            {!pushSupported ? (
              <p className="setting-hint">
                Máy chủ hiện chưa kích hoạt dịch vụ thông báo đẩy.
              </p>
            ) : needsIosInstall ? (
              <p className="setting-hint setting-hint--warn">
                Trên iPhone/iPad: chọn Chia sẻ → Thêm vào Màn hình chính để bật
                thông báo đẩy.
              </p>
            ) : !browserPushCapable ? (
              <p className="setting-hint setting-hint--warn">
                {!isSecureContext
                  ? "Trình duyệt cần kết nối HTTPS (hoặc localhost) để bật thông báo đẩy."
                  : "Trình duyệt hiện tại không hỗ trợ Web Push API."}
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
                    ? "Đang xử lý..."
                    : pushSubscribed
                      ? "Tắt thông báo đẩy"
                      : "Bật thông báo đẩy"}
                </button>
                {pushSubscribed && (
                  <button
                    type="button"
                    className="btn btn--sm"
                    disabled={pushBusy}
                    onClick={() => void onSendTestPush()}
                  >
                    Gửi thử thông báo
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

          <div className="field-group">
            <span className="field-label">Điều khiển giọng nói (Voice)</span>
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
            <span className="field-label">Địa chỉ truy cập điện thoại</span>
            {accessUrls.length === 0 ? (
              <p className="empty-state-desc">Đang phát hiện địa chỉ mạng...</p>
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
                      {copiedUrl === ep.url ? "Đã chép" : "Chép"}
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
              {loggingOut ? "Đang đăng xuất..." : "Đăng xuất PIN"}
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
