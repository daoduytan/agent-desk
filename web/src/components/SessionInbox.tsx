import { useMemo, useState } from "react";
import type {
  AgentType,
  PendingPermissionInfo,
  Project,
  ServerStreamingTurn,
  Session,
  SessionStatus,
  WsConnectionStatus,
} from "../types";

type QuickFilter = "all" | "attention" | "running";

interface SessionInboxProps {
  appName: string;
  wsStatus: WsConnectionStatus;
  sessions: Session[];
  projects: Project[];
  pendingPermissions: PendingPermissionInfo[];
  streamingTurns: Record<string, ServerStreamingTurn>;
  loading: boolean;
  error: string | null;
  onDismissError: () => void;
  onRefresh: () => void;
  onSelectSession: (sessionId: string) => void;
  onOpenNewSession: () => void;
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

function statusLabel(status: SessionStatus): string {
  switch (status) {
    case "running":
      return "Đang chạy";
    case "waiting_permission":
      return "Cần duyệt";
    case "error":
      return "Lỗi";
    case "idle":
    default:
      return "Chờ";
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
  if (permCount > 0) return "waiting_permission";
  if (hasStreamingTurn) return "running";
  return session.status;
}

export function SessionInbox({
  appName,
  wsStatus,
  sessions,
  projects,
  pendingPermissions,
  streamingTurns,
  loading,
  error,
  onDismissError,
  onRefresh,
  onSelectSession,
  onOpenNewSession,
  onOpenSettings,
}: SessionInboxProps) {
  const [search, setSearch] = useState("");
  const [quickFilter, setQuickFilter] = useState<QuickFilter>("all");
  const [selectedProject, setSelectedProject] = useState<string>("all");

  const permsBySession = useMemo(() => {
    const map = new Map<string, PendingPermissionInfo[]>();
    for (const perm of pendingPermissions) {
      const list = map.get(perm.sessionId) ?? [];
      list.push(perm);
      map.set(perm.sessionId, list);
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
    for (const sess of sessions) {
      const st = effectiveStatus(
        sess,
        permsBySession.get(sess.id)?.length ?? 0,
        Boolean(streamingTurns[sess.id])
      );
      if (st === "waiting_permission") attention += 1;
      if (st === "running") running += 1;
    }
    return { attention, running };
  }, [sessions, permsBySession, streamingTurns]);

  const visibleSessions = useMemo(() => {
    const q = search.trim().toLowerCase();
    const filtered = sessions.filter((sess) => {
      const permCount = permsBySession.get(sess.id)?.length ?? 0;
      const st = effectiveStatus(sess, permCount, Boolean(streamingTurns[sess.id]));

      if (quickFilter === "attention" && st !== "waiting_permission") {
        return false;
      }
      if (quickFilter === "running" && st !== "running") {
        return false;
      }
      if (selectedProject !== "all" && sess.projectName !== selectedProject) {
        return false;
      }
      if (q.length > 0) {
        const haystack = [
          sess.title,
          sess.projectName,
          sess.workspacePath,
          sess.summary,
          sess.id,
        ]
          .join(" ")
          .toLowerCase();
        if (!haystack.includes(q)) return false;
      }
      return true;
    });

    return [...filtered].sort((a, b) => {
      const aPerm = permsBySession.get(a.id)?.length ?? 0;
      const bPerm = permsBySession.get(b.id)?.length ?? 0;
      if (aPerm !== bPerm) return bPerm - aPerm;

      const aStatus = effectiveStatus(a, aPerm, Boolean(streamingTurns[a.id]));
      const bStatus = effectiveStatus(b, bPerm, Boolean(streamingTurns[b.id]));
      const rank = (s: SessionStatus) =>
        s === "waiting_permission" ? 3 : s === "running" ? 2 : s === "error" ? 1 : 0;
      if (rank(aStatus) !== rank(bStatus)) return rank(bStatus) - rank(aStatus);

      const aPinned = a.pinnedAt ?? 0;
      const bPinned = b.pinnedAt ?? 0;
      if (aPinned !== bPinned) return bPinned - aPinned;

      return b.updatedAt - a.updatedAt;
    });
  }, [sessions, permsBySession, streamingTurns, quickFilter, selectedProject, search]);

  return (
    <>
      <header className="top-header">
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
            className="icon-btn icon-btn--primary"
            aria-label="Tạo phiên mới"
            title="Tạo phiên mới"
            onClick={onOpenNewSession}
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
            placeholder="Tìm phiên, dự án..."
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
        </div>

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
                  onClick={() => {
                    setSearch("");
                    setQuickFilter("all");
                    setSelectedProject("all");
                  }}
                >
                  Xóa bộ lọc
                </button>
              ) : (
                <button
                  type="button"
                  className="btn btn--primary btn--sm"
                  onClick={onOpenNewSession}
                >
                  + Tạo phiên mới
                </button>
              )}
              <button type="button" className="btn btn--sm" onClick={onRefresh}>
                Làm mới
              </button>
            </div>
          </div>
        ) : (
          visibleSessions.map((session) => {
            const perms = permsBySession.get(session.id) ?? [];
            const st = effectiveStatus(
              session,
              perms.length,
              Boolean(streamingTurns[session.id])
            );
            const title =
              session.title.trim() ||
              session.summary.trim() ||
              `Phiên ${session.id.slice(0, 8)}`;

            return (
              <button
                key={session.id}
                type="button"
                className={`session-card ${
                  perms.length > 0 ? "session-card--permission" : ""
                }`}
                onClick={() => onSelectSession(session.id)}
              >
                <div className="session-card-top">
                  <h2 className="session-card-title">{title}</h2>
                  <span className={`status-pill status-pill--${st}`}>
                    <span className="status-dot" />
                    {statusLabel(st)}
                  </span>
                </div>

                <div className="session-card-meta">
                  <span className="agent-badge">
                    {session.agentType === "antigravity" && (
                      <img
                        src="/agent-logo/antigravity-color.webp"
                        alt="Antigravity"
                      />
                    )}
                    {agentDisplayName(session.agentType)}
                  </span>
                  {session.projectName && (
                    <span className="project-tag">{session.projectName}</span>
                  )}
                  {session.updatedAt > 0 && (
                    <span>{formatRelativeTime(session.updatedAt)}</span>
                  )}
                </div>

                {perms.length > 0 && (
                  <div className="perm-alert-strip">
                    <span>
                      ⚠ {perms.length} quyền chờ duyệt: {perms[0].summary}
                    </span>
                  </div>
                )}
              </button>
            );
          })
        )}
      </main>
    </>
  );
}
