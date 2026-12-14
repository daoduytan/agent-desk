import { useState } from "react";
import { setKeepAwake } from "../api";
import type {
  AccessEndpoint,
  AppInfo,
  WsConnectionStatus,
} from "../types";

interface SettingsSheetProps {
  open: boolean;
  appInfo: AppInfo;
  wsStatus: WsConnectionStatus;
  keepAwake: boolean;
  accessUrls: AccessEndpoint[];
  authRequired: boolean;
  onKeepAwakeUpdated: (enabled: boolean) => void;
  onLogout: () => Promise<void>;
  onClose: () => void;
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
  accessUrls,
  authRequired,
  onKeepAwakeUpdated,
  onLogout,
  onClose,
}: SettingsSheetProps) {
  const [toggling, setToggling] = useState(false);
  const [loggingOut, setLoggingOut] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copiedUrl, setCopiedUrl] = useState<string | null>(null);

  if (!open) return null;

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
