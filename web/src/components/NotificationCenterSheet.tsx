import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  filterNotifications,
  formatNotificationBadge,
  notificationRecordToHash,
  type NotificationCategoryFilter,
  type NotificationReadFilter,
} from "../lib/notificationCenter";
import type {
  NotificationCategory,
  NotificationPreferences,
  NotificationRecord,
  NotificationSeverity,
} from "../types";
import {
  BellIcon,
  CheckCheckIcon,
  CloseIcon,
  SettingsIcon,
  TrashIcon,
} from "./MobileIcons";

export interface NotificationCenterSheetProps {
  open: boolean;
  notifications: readonly NotificationRecord[];
  unreadCount: number;
  preferences?: NotificationPreferences | null;
  readFilter?: NotificationReadFilter;
  categoryFilter?: NotificationCategoryFilter;
  loading?: boolean;
  busy?: boolean;
  error?: string | null;
  onClose: () => void;
  onMarkRead: (id: string) => void | Promise<void>;
  onMarkAllRead: () => void | Promise<void>;
  onDelete: (id: string) => void | Promise<void>;
  onClearAll: () => void | Promise<void>;
  onOpenSettings: () => void;
  onOpenNotification?: (record: NotificationRecord) => void;
  onReadFilterChange?: (filter: NotificationReadFilter) => void;
  onCategoryFilterChange?: (filter: NotificationCategoryFilter) => void;
  onRefresh?: () => void | Promise<void>;
}

const READ_FILTERS: readonly {
  value: NotificationReadFilter;
  label: string;
}[] = [
  { value: "all", label: "Tất cả" },
  { value: "unread", label: "Chưa đọc" },
];

const CATEGORY_FILTERS: readonly {
  value: NotificationCategoryFilter;
  label: string;
}[] = [
  { value: "all", label: "Tất cả" },
  { value: "session", label: "Session" },
  { value: "git", label: "Git" },
  { value: "workflow", label: "Workflow" },
  { value: "update", label: "Cập nhật" },
];

const CATEGORY_LABELS: Record<NotificationCategory, string> = {
  session: "Session",
  git: "Git",
  workflow: "Workflow",
  update: "Cập nhật",
};

const SEVERITY_LABELS: Record<NotificationSeverity, string> = {
  info: "Thông tin",
  success: "Thành công",
  warning: "Cảnh báo",
  error: "Lỗi",
};

function formatNotificationRelativeTime(
  epochMs: number,
  nowMs: number
): string {
  if (!Number.isFinite(epochMs) || epochMs <= 0) return "";
  const referenceMs = Number.isFinite(nowMs) ? nowMs : Date.now();
  const diffSec = Math.max(0, Math.floor((referenceMs - epochMs) / 1000));
  if (diffSec < 60) return "vừa xong";
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) return `${diffMin} phút trước`;
  const diffHr = Math.floor(diffMin / 60);
  if (diffHr < 24) return `${diffHr} giờ trước`;
  const diffDay = Math.floor(diffHr / 24);
  if (diffDay < 30) return `${diffDay} ngày trước`;
  return new Date(epochMs).toLocaleDateString("vi-VN");
}

function safeIsoTimestamp(epochMs: number): string | undefined {
  if (!Number.isFinite(epochMs) || epochMs <= 0) return undefined;
  const date = new Date(epochMs);
  if (Number.isNaN(date.getTime())) return undefined;
  return date.toISOString();
}

function notificationRecordHash(record: NotificationRecord): string {
  const url = notificationRecordToHash(record);
  if (url.startsWith("/#")) return url.slice(1);
  if (url.startsWith("#")) return url;
  return `#${url}`;
}

function normalizeUnreadCount(count: number): number {
  if (!Number.isFinite(count)) {
    return count === Number.POSITIVE_INFINITY
      ? Number.MAX_SAFE_INTEGER
      : 0;
  }
  return Math.max(0, Math.floor(count));
}

export function NotificationCenterSheet({
  open,
  notifications,
  unreadCount,
  preferences,
  readFilter,
  categoryFilter,
  loading = false,
  busy = false,
  error,
  onClose,
  onMarkRead,
  onMarkAllRead,
  onDelete,
  onClearAll,
  onOpenSettings,
  onOpenNotification,
  onReadFilterChange,
  onCategoryFilterChange,
  onRefresh,
}: NotificationCenterSheetProps) {
  const [localReadFilter, setLocalReadFilter] =
    useState<NotificationReadFilter>("all");
  const [localCategoryFilter, setLocalCategoryFilter] =
    useState<NotificationCategoryFilter>("all");
  const [actionError, setActionError] = useState<string | null>(null);
  const [pendingAction, setPendingAction] = useState(false);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const pendingRef = useRef(false);

  const activeReadFilter = readFilter ?? localReadFilter;
  const activeCategoryFilter = categoryFilter ?? localCategoryFilter;
  const safeUnreadCount = normalizeUnreadCount(unreadCount);

  useEffect(() => {
    if (!open) return;
    setActionError(null);
    setNowMs(Date.now());
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const id = window.setInterval(() => setNowMs(Date.now()), 60_000);
    return () => window.clearInterval(id);
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        onClose();
      }
    };
    document.addEventListener("keydown", handleKeyDown);
    return () => document.removeEventListener("keydown", handleKeyDown);
  }, [open, onClose]);

  const runAction = useCallback(
    async (action: () => void | Promise<void>) => {
      if (pendingRef.current) return;
      pendingRef.current = true;
      setPendingAction(true);
      setActionError(null);
      try {
        await action();
      } catch (err) {
        setActionError(
          err instanceof Error && err.message.trim().length > 0
            ? err.message
            : "Không thể thực hiện thao tác thông báo."
        );
      } finally {
        pendingRef.current = false;
        setPendingAction(false);
      }
    },
    []
  );

  const visibleNotifications = useMemo(
    () =>
      filterNotifications(notifications, {
        read: activeReadFilter,
        category: activeCategoryFilter,
      }),
    [notifications, activeReadFilter, activeCategoryFilter]
  );

  const normalizedNotifications = useMemo(
    () =>
      notifications.map((record) => {
        const title = record.title.trim() || "Thông báo";
        const subtitle = record.subtitle?.trim() ?? "";
        const body = record.body.trim();
        const projectName = record.projectName?.trim() ?? "";
        const severity: NotificationSeverity = record.severity ?? "info";
        return {
          record,
          title,
          subtitle,
          body,
          projectName,
          severity,
          unread: record.readAtMs == null,
          relativeTime: formatNotificationRelativeTime(
            record.createdAtMs,
            nowMs
          ),
          isoTimestamp: safeIsoTimestamp(record.createdAtMs),
        };
      }),
    [notifications, nowMs]
  );

  const visibleById = useMemo(() => {
    const ids = new Set<string>();
    for (const record of visibleNotifications) ids.add(record.id);
    return ids;
  }, [visibleNotifications]);

  const visibleCards = useMemo(
    () =>
      normalizedNotifications.filter((item) =>
        visibleById.has(item.record.id)
      ),
    [normalizedNotifications, visibleById]
  );

  if (!open) return null;

  const hasNotifications = notifications.length > 0;
  const hasUnread =
    safeUnreadCount > 0 ||
    notifications.some((record) => record.readAtMs == null);
  const masterMuted = preferences?.enabled === false;
  const actionsDisabled = busy || pendingAction;
  const unreadLabel = formatNotificationBadge(safeUnreadCount) ?? "0";
  const displayError = actionError ?? error ?? null;
  const onlyUnreadFilter =
    activeReadFilter === "unread" && activeCategoryFilter === "all";

  const handleReadFilterSelect = (next: NotificationReadFilter) => {
    if (readFilter === undefined) setLocalReadFilter(next);
    onReadFilterChange?.(next);
    setActionError(null);
  };

  const handleCategoryFilterSelect = (next: NotificationCategoryFilter) => {
    if (categoryFilter === undefined) setLocalCategoryFilter(next);
    onCategoryFilterChange?.(next);
    setActionError(null);
  };

  const handleResetFilters = () => {
    if (readFilter === undefined) setLocalReadFilter("all");
    if (categoryFilter === undefined) setLocalCategoryFilter("all");
    onReadFilterChange?.("all");
    onCategoryFilterChange?.("all");
  };

  const handleMarkAllRead = () => {
    if (actionsDisabled || !hasUnread) return;
    void runAction(onMarkAllRead);
  };

  const handleClearAll = () => {
    if (actionsDisabled || !hasNotifications) return;
    void runAction(onClearAll);
  };

  const handleDelete = (id: string) => {
    if (actionsDisabled) return;
    void runAction(() => onDelete(id));
  };

  const handleOpenNotification = (record: NotificationRecord) => {
    if (actionsDisabled) return;
    if (record.readAtMs == null) {
      void runAction(() => onMarkRead(record.id));
    }
    if (onOpenNotification) {
      onOpenNotification(record);
    } else {
      const hash = notificationRecordHash(record);
      if (window.location.hash !== hash) {
        window.location.hash = hash;
      }
    }
    onClose();
  };

  const handleOpenSettings = () => {
    onClose();
    onOpenSettings();
  };

  const renderEmptyState = () => {
    if (loading && !hasNotifications) {
      return (
        <div className="notif-empty" role="status">
          <div className="notif-empty-icon" aria-hidden="true">
            <BellIcon size={24} />
          </div>
          <p className="notif-empty-title">Đang tải thông báo...</p>
          <p className="notif-empty-desc">
            Đang đồng bộ danh sách thông báo mới nhất.
          </p>
        </div>
      );
    }

    if (!hasNotifications) {
      return (
        <div className="notif-empty">
          <div className="notif-empty-icon" aria-hidden="true">
            <BellIcon size={24} />
          </div>
          <p className="notif-empty-title">Chưa có thông báo</p>
          <p className="notif-empty-desc">
            Thông báo về phiên, git, workflow và cập nhật ứng dụng sẽ xuất hiện
            tại đây.
          </p>
          <div className="notif-empty-actions">
            {onRefresh && (
              <button
                type="button"
                className="btn btn--sm"
                disabled={actionsDisabled || loading}
                onClick={() => void runAction(onRefresh)}
              >
                Làm mới
              </button>
            )}
            <button
              type="button"
              className="btn btn--sm"
              disabled={actionsDisabled}
              onClick={handleOpenSettings}
            >
              <SettingsIcon size={14} />
              Cài đặt
            </button>
          </div>
        </div>
      );
    }

    const emptyTitle = onlyUnreadFilter
      ? "Không còn thông báo chưa đọc"
      : "Không có thông báo phù hợp";
    const emptyDesc = onlyUnreadFilter
      ? "Bạn đã đọc hết thông báo hiện có."
      : `Không có thông báo nào thuộc mục ${
          CATEGORY_LABELS[
            activeCategoryFilter as NotificationCategory
          ] ?? activeCategoryFilter
        }${activeReadFilter === "unread" ? " chưa đọc" : ""}.`;

    return (
      <div className="notif-empty">
        <div className="notif-empty-icon" aria-hidden="true">
          <BellIcon size={24} />
        </div>
        <p className="notif-empty-title">{emptyTitle}</p>
        <p className="notif-empty-desc">{emptyDesc}</p>
        <div className="notif-empty-actions">
          <button
            type="button"
            className="btn btn--sm"
            onClick={handleResetFilters}
          >
            {onlyUnreadFilter ? "Xem tất cả" : "Xoá bộ lọc"}
          </button>
        </div>
      </div>
    );
  };

  return (
    <div
      className="sheet-backdrop notif-sheet-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Trung tâm thông báo"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="sheet notif-sheet">
        <div className="sheet-handle" />

        <div className="sheet-header notif-sheet-header">
          <div className="notif-sheet-title-row">
            <div className="notif-sheet-title-group">
              <h2 className="sheet-title">Thông báo</h2>
              <span
                className={`notif-header-count tabular${
                  safeUnreadCount === 0 ? " is-zero" : ""
                }`}
                aria-label={`${unreadLabel} chưa đọc`}
              >
                {unreadLabel} chưa đọc
              </span>
            </div>
            <div className="notif-header-icon-actions">
              <button
                type="button"
                className="icon-btn notif-icon-btn"
                aria-label="Cài đặt thông báo"
                title="Cài đặt thông báo"
                disabled={actionsDisabled}
                onClick={handleOpenSettings}
              >
                <SettingsIcon size={17} />
              </button>
              <button
                type="button"
                className="icon-btn notif-icon-btn"
                aria-label="Đóng trung tâm thông báo"
                title="Đóng"
                onClick={onClose}
              >
                <CloseIcon size={17} />
              </button>
            </div>
          </div>

          <div className="notif-header-actions">
            <button
              type="button"
              className="notif-header-action-btn"
              disabled={actionsDisabled || !hasUnread}
              onClick={handleMarkAllRead}
            >
              <CheckCheckIcon size={15} />
              <span>Đọc hết</span>
            </button>
            <button
              type="button"
              className="notif-header-action-btn notif-header-action-btn--danger"
              disabled={actionsDisabled || !hasNotifications}
              onClick={handleClearAll}
            >
              <TrashIcon size={15} />
              <span>Xoá hết</span>
            </button>
          </div>
        </div>

        <div className="sheet-body notif-sheet-body">
          {masterMuted && (
            <div className="notif-muted-banner" role="status">
              <div className="notif-muted-copy">
                <span className="notif-muted-title">
                  Thông báo đang tắt
                </span>
                <span className="notif-muted-desc">
                  Bật lại trong Cài đặt để nhận thông báo mới.
                </span>
              </div>
              <button
                type="button"
                className="notif-muted-settings-btn"
                disabled={actionsDisabled}
                onClick={handleOpenSettings}
              >
                <SettingsIcon size={14} />
                <span>Cài đặt</span>
              </button>
            </div>
          )}

          {displayError && (
            <div className="banner banner--error notif-banner" role="alert">
              <span>{displayError}</span>
              {onRefresh && (
                <button
                  type="button"
                  className="notif-banner-action"
                  disabled={actionsDisabled || loading}
                  onClick={() => void runAction(onRefresh)}
                >
                  Thử lại
                </button>
              )}
            </div>
          )}

          <div className="notif-filter-bar">
            <div
              className="notif-read-toggle"
              role="tablist"
              aria-label="Lọc theo trạng thái đọc"
            >
              {READ_FILTERS.map((filter) => {
                const active = activeReadFilter === filter.value;
                return (
                  <button
                    key={filter.value}
                    type="button"
                    role="tab"
                    aria-selected={active}
                    className={`notif-read-toggle-btn${
                      active ? " is-active" : ""
                    }`}
                    onClick={() => handleReadFilterSelect(filter.value)}
                  >
                    {filter.value === "unread" && (
                      <span
                        className="notif-read-toggle-dot"
                        aria-hidden="true"
                      />
                    )}
                    <span>{filter.label}</span>
                  </button>
                );
              })}
            </div>

            <div
              className="chip-row notif-category-row"
              role="group"
              aria-label="Lọc theo danh mục"
            >
              {CATEGORY_FILTERS.map((category) => {
                const active = activeCategoryFilter === category.value;
                return (
                  <button
                    key={category.value}
                    type="button"
                    className={`chip notif-category-chip${
                      active ? " chip--active" : ""
                    }`}
                    aria-pressed={active}
                    onClick={() => handleCategoryFilterSelect(category.value)}
                  >
                    {category.label}
                  </button>
                );
              })}
            </div>
          </div>

          {visibleCards.length === 0 ? (
            renderEmptyState()
          ) : (
            <ul className="notif-list" aria-label="Danh sách thông báo">
              {visibleCards.map((item) => {
                const {
                  record,
                  title,
                  subtitle,
                  body,
                  projectName,
                  severity,
                  unread,
                  relativeTime,
                  isoTimestamp,
                } = item;
                const categoryLabel =
                  CATEGORY_LABELS[record.category] ?? record.category;
                const severityLabel =
                  SEVERITY_LABELS[severity] ?? SEVERITY_LABELS.info;
                return (
                  <li
                    key={record.id}
                    className={`notif-card notif-card--${severity}${
                      unread ? " notif-card--unread" : ""
                    }`}
                  >
                    <button
                      type="button"
                      className="notif-card-main"
                      disabled={actionsDisabled}
                      aria-label={`${unread ? "Chưa đọc: " : ""}${title}`}
                      onClick={() => handleOpenNotification(record)}
                    >
                      <span
                        className={`notif-severity-badge notif-severity-badge--${severity}`}
                        role="img"
                        aria-label={`Mức độ: ${severityLabel}`}
                        title={severityLabel}
                      >
                        <span
                          className="notif-severity-dot"
                          aria-hidden="true"
                        />
                      </span>

                      <span className="notif-card-content">
                        <span className="notif-card-head">
                          <span className="notif-card-title-row">
                            {unread && (
                              <span
                                className="notif-unread-dot"
                                aria-hidden="true"
                              />
                            )}
                            <span className="notif-card-title">{title}</span>
                          </span>
                          {relativeTime && (
                            <time
                              className="notif-card-time"
                              dateTime={isoTimestamp}
                              title={isoTimestamp}
                            >
                              {relativeTime}
                            </time>
                          )}
                        </span>

                        {subtitle && (
                          <span className="notif-card-subtitle">
                            {subtitle}
                          </span>
                        )}
                        {body && (
                          <span className="notif-card-body">{body}</span>
                        )}

                        <span className="notif-card-meta">
                          <span
                            className={`notif-category-tag notif-category-tag--${record.category}`}
                          >
                            {categoryLabel}
                          </span>
                          {projectName && (
                            <span className="notif-project-tag">
                              {projectName}
                            </span>
                          )}
                        </span>
                      </span>
                    </button>

                    <button
                      type="button"
                      className="notif-card-delete"
                      aria-label={`Xoá thông báo: ${title}`}
                      title="Xoá thông báo"
                      disabled={actionsDisabled}
                      onClick={() => handleDelete(record.id)}
                    >
                      <TrashIcon size={15} />
                    </button>
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      </div>
    </div>
  );
}
