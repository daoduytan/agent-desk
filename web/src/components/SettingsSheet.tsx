import { useEffect, useMemo, useState } from "react";
import { setAutoApprove, setKeepAwake } from "../api";
import type {
  AccessEndpoint,
  AppInfo,
  AutoApproveConfig,
  AutoApproveScope,
  Project,
  Session,
  WsConnectionStatus,
} from "../types";

interface SettingsSheetProps {
  open: boolean;
  appInfo: AppInfo;
  wsStatus: WsConnectionStatus;
  keepAwake: boolean;
  remoteIntercept: boolean;
  autoApprove: AutoApproveConfig;
  projects: Project[];
  sessions: Session[];
  pushSupported: boolean;
  pushSubscribed: boolean;
  pushBusy: boolean;
  pushMessage: string | null;
  accessUrls: AccessEndpoint[];
  authRequired: boolean;
  onKeepAwakeUpdated: (enabled: boolean) => void;
  onAutoApproveUpdated: (config: AutoApproveConfig) => void;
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
  pushSupported,
  pushSubscribed,
  pushBusy,
  pushMessage,
  accessUrls,
  authRequired,
  onKeepAwakeUpdated,
  onAutoApproveUpdated,
  onToggleRemoteIntercept,
  onTogglePush,
  onSendTestPush,
  onLogout,
  onClose,
}: SettingsSheetProps) {
  const [toggling, setToggling] = useState(false);
  const [togglingIntercept, setTogglingIntercept] = useState(false);
  const [togglingAutoApproveKey, setTogglingAutoApproveKey] = useState<
    string | null
  >(null);
  const [loggingOut, setLoggingOut] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copiedUrl, setCopiedUrl] = useState<string | null>(null);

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
    if (open) {
      setError(null);
    }
  }, [open]);

  if (!open) return null;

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
