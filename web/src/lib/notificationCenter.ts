import type {
  NotificationCategory,
  NotificationKind,
  NotificationPreferences,
  NotificationPreferencesPatch,
  NotificationRecord,
  NotificationTarget,
} from "../types.ts";

/** Maximum number of notification records kept in the in-memory PWA list. */
export const MAX_NOTIFICATION_RECORDS = 200;

/** Default hash route opened when a notification has no specific target. */
export const DEFAULT_NOTIFICATION_HASH = "/#/";

export const NOTIFICATION_CATEGORIES: readonly NotificationCategory[] = [
  "session",
  "git",
  "workflow",
  "update",
] as const;

export const NOTIFICATION_KINDS: readonly NotificationKind[] = [
  "session_done",
  "session_error",
  "session_permission",
  "git_new_pr",
  "workflow_checkpoint",
  "workflow_status",
  "automation_status",
  "app_update",
] as const;

export const NOTIFICATION_KINDS_BY_CATEGORY: Record<
  NotificationCategory,
  readonly NotificationKind[]
> = {
  session: ["session_done", "session_error", "session_permission"],
  git: ["git_new_pr"],
  workflow: [
    "workflow_checkpoint",
    "workflow_status",
    "automation_status",
  ],
  update: ["app_update"],
};

export const NOTIFICATION_PREFERENCE_KEYS = [
  "enabled",
  "sessionDone",
  "sessionError",
  "sessionPermission",
  "gitNewPr",
  "workflowCheckpoint",
  "workflowStatus",
  "automationStatus",
  "appUpdate",
] as const satisfies readonly (keyof NotificationPreferences)[];

const NOTIFICATION_PREFERENCE_KEY_BY_KIND: Record<
  NotificationKind,
  keyof NotificationPreferences
> = {
  session_done: "sessionDone",
  session_error: "sessionError",
  session_permission: "sessionPermission",
  git_new_pr: "gitNewPr",
  workflow_checkpoint: "workflowCheckpoint",
  workflow_status: "workflowStatus",
  automation_status: "automationStatus",
  app_update: "appUpdate",
};

/** Returns fresh Tier-1 notification preferences with every switch enabled. */
export function defaultNotificationPreferences(): NotificationPreferences {
  return {
    enabled: true,
    sessionDone: true,
    sessionError: true,
    sessionPermission: true,
    gitNewPr: true,
    workflowCheckpoint: true,
    workflowStatus: true,
    automationStatus: true,
    appUpdate: true,
  };
}

/** Returns the parent category for a notification kind. */
export function notificationCategoryForKind(
  kind: NotificationKind
): NotificationCategory {
  switch (kind) {
    case "session_done":
    case "session_error":
    case "session_permission":
      return "session";
    case "git_new_pr":
      return "git";
    case "workflow_checkpoint":
    case "workflow_status":
    case "automation_status":
      return "workflow";
    case "app_update":
      return "update";
  }
}

/** Merges non-undefined patch fields onto the current Tier-1 preferences. */
export function applyNotificationPreferencesPatch(
  current: NotificationPreferences,
  patch?: NotificationPreferencesPatch | null
): NotificationPreferences {
  const next: NotificationPreferences = { ...current };
  if (!patch) return next;
  for (const key of NOTIFICATION_PREFERENCE_KEYS) {
    const value = patch[key];
    if (typeof value === "boolean") {
      next[key] = value;
    }
  }
  return next;
}

/**
 * Returns `true` when `kind` is permitted by Tier-1 preferences.
 * Missing preference fields default to enabled, matching the Rust core defaults.
 */
export function isNotificationKindAllowed(
  kind: NotificationKind,
  prefs?: NotificationPreferences | null
): boolean {
  if (prefs?.enabled === false) return false;
  const key = NOTIFICATION_PREFERENCE_KEY_BY_KIND[kind];
  if (!key) return false;
  return prefs ? prefs[key] !== false : true;
}

/** Returns `true` when the master switch and at least one kind in `category` are enabled. */
export function isNotificationCategoryAllowed(
  category: NotificationCategory,
  prefs?: NotificationPreferences | null
): boolean {
  if (prefs?.enabled === false) return false;
  const kinds = NOTIFICATION_KINDS_BY_CATEGORY[category] ?? [];
  return kinds.some((kind) => isNotificationKindAllowed(kind, prefs));
}

export type VoiceToastKind = "completed" | "permission" | "error";

const VOICE_TOAST_KIND_TO_NOTIFICATION_KIND: Record<string, NotificationKind> =
  {
    completed: "session_done",
    done: "session_done",
    error: "session_error",
    permission: "session_permission",
    warn: "session_permission",
  };

/**
 * Returns `true` when an in-app toast for a voice/session event should be shown,
 * honoring the master switch and per-kind Tier-1 preferences.
 */
export function isVoiceToastAllowed(
  kind: VoiceToastKind | NotificationKind | "done" | "warn",
  prefs?: NotificationPreferences | null
): boolean {
  const mapped =
    VOICE_TOAST_KIND_TO_NOTIFICATION_KIND[kind] ?? (kind as NotificationKind);
  if (!NOTIFICATION_KINDS.includes(mapped)) return false;
  return isNotificationKindAllowed(mapped, prefs);
}

/**
 * Formats an unread badge count: hides zero (returns `null`), otherwise returns
 * the decimal count capped at `"99+"`.
 */
export function formatNotificationBadge(count: number): string | null {
  if (!Number.isFinite(count)) {
    return count === Number.POSITIVE_INFINITY ? "99+" : null;
  }
  const normalized = Math.max(0, Math.floor(count));
  if (normalized === 0) return null;
  if (normalized > 99) return "99+";
  return String(normalized);
}

function trimmedNonEmpty(raw: string | null | undefined): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  return trimmed.length > 0 ? trimmed : null;
}

/** Percent-encodes matching Rust's unreserved-character-only URI encoding. */
function encodeUriComponentRust(raw: string): string {
  return encodeURIComponent(raw).replace(
    /[!'()*]/g,
    (ch) => `%${ch.charCodeAt(0).toString(16).toUpperCase()}`
  );
}

/** Converts a typed notification target into its PWA hash URL. */
export function notificationTargetToHash(
  target?: NotificationTarget | null
): string {
  if (!target) return DEFAULT_NOTIFICATION_HASH;
  switch (target.type) {
    case "session": {
      const sessionId = trimmedNonEmpty(target.sessionId);
      if (!sessionId) return DEFAULT_NOTIFICATION_HASH;
      const subagentId = trimmedNonEmpty(target.subagentId);
      return subagentId
        ? `/#/session/${encodeUriComponentRust(sessionId)}/subagent/${encodeUriComponentRust(subagentId)}`
        : `/#/session/${encodeUriComponentRust(sessionId)}`;
    }
    case "pull_request": {
      const repoId = trimmedNonEmpty(target.repoId);
      if (!repoId || !(target.number > 0)) return "/#/prs";
      return `/#/prs/${encodeUriComponentRust(repoId)}/${target.number}`;
    }
    case "workflow_run": {
      const featureId = trimmedNonEmpty(target.featureId);
      if (featureId) {
        return `/#/features?feature=${encodeUriComponentRust(featureId)}`;
      }
      const sessionId = trimmedNonEmpty(target.sessionId);
      if (sessionId) {
        return `/#/session/${encodeUriComponentRust(sessionId)}`;
      }
      const runId = trimmedNonEmpty(target.runId);
      if (runId) {
        return `/#/workflows?tab=runs&run=${encodeUriComponentRust(runId)}`;
      }
      return "/#/workflows?tab=runs";
    }
    case "automation_job": {
      const sessionId = trimmedNonEmpty(target.sessionId);
      if (sessionId) {
        return `/#/session/${encodeUriComponentRust(sessionId)}`;
      }
      const jobId = trimmedNonEmpty(target.jobId);
      if (jobId) {
        return `/#/workflows?tab=schedules&job=${encodeUriComponentRust(jobId)}`;
      }
      return "/#/workflows?tab=schedules";
    }
    case "app_update": {
      const version = trimmedNonEmpty(target.version);
      if (version) {
        return `/#/settings?tab=updates&version=${encodeUriComponentRust(version)}`;
      }
      return "/#/settings?tab=updates";
    }
    default:
      return DEFAULT_NOTIFICATION_HASH;
  }
}

/** Resolves the PWA hash URL for a stored notification record. */
export function notificationRecordToHash(
  record: Pick<NotificationRecord, "target">
): string {
  return notificationTargetToHash(record.target);
}

export type NotificationReadFilter = "all" | "unread";
export type NotificationCategoryFilter = "all" | NotificationCategory;

export const NOTIFICATION_READ_FILTERS: readonly NotificationReadFilter[] = [
  "all",
  "unread",
] as const;

export const NOTIFICATION_CATEGORY_FILTERS: readonly NotificationCategoryFilter[] =
  ["all", "session", "git", "workflow", "update"] as const;

export interface NotificationFilterOptions {
  read?: NotificationReadFilter;
  category?: NotificationCategoryFilter;
  kind?: NotificationKind | "all";
}

/** Returns `true` when a record matches the supplied read/category/kind filters. */
export function matchesNotificationFilters(
  record: NotificationRecord,
  filters: NotificationFilterOptions = {}
): boolean {
  const read = filters.read ?? "all";
  if (read === "unread" && record.readAtMs != null) return false;
  const category = filters.category ?? "all";
  if (category !== "all" && record.category !== category) return false;
  const kind = filters.kind ?? "all";
  if (kind !== "all" && record.kind !== kind) return false;
  return true;
}

/**
 * Filters notifications by read status and category while preserving order.
 * Accepts either positional filters or a single options object.
 */
export function filterNotifications(
  records: readonly NotificationRecord[],
  readOrFilters: NotificationReadFilter | NotificationFilterOptions = "all",
  category: NotificationCategoryFilter = "all"
): NotificationRecord[] {
  const filters: NotificationFilterOptions =
    typeof readOrFilters === "string"
      ? { read: readOrFilters, category }
      : readOrFilters;
  return records.filter((record) =>
    matchesNotificationFilters(record, filters)
  );
}

/** Deduplicates by ID (keeping the first occurrence) and caps at `maxRecords`. */
export function normalizeNotificationRecords(
  records: readonly NotificationRecord[],
  maxRecords = MAX_NOTIFICATION_RECORDS
): NotificationRecord[] {
  const limit = Number.isFinite(maxRecords)
    ? Math.max(0, Math.floor(maxRecords))
    : Number.POSITIVE_INFINITY;
  if (limit === 0) return [];
  const seen = new Set<string>();
  const result: NotificationRecord[] = [];
  for (const record of records) {
    if (!record || seen.has(record.id)) continue;
    seen.add(record.id);
    result.push(record);
    if (result.length >= limit) break;
  }
  return result;
}

/**
 * Prepends `record` to the list, replacing any existing record with the same ID,
 * deduplicating, and enforcing the 200-record cap by pruning from the tail.
 */
export function upsertNotificationRecord(
  records: readonly NotificationRecord[],
  record: NotificationRecord,
  maxRecords = MAX_NOTIFICATION_RECORDS
): NotificationRecord[] {
  const limit = Number.isFinite(maxRecords)
    ? Math.max(0, Math.floor(maxRecords))
    : Number.POSITIVE_INFINITY;
  if (limit === 0) return [];
  const seen = new Set<string>([record.id]);
  const result: NotificationRecord[] = [record];
  for (const item of records) {
    if (!item || seen.has(item.id)) continue;
    seen.add(item.id);
    result.push(item);
    if (result.length >= limit) break;
  }
  return result;
}

/** Pure in-memory Notification Center state (mirrors the desktop shell state). */
export interface NotificationCenterState {
  items: NotificationRecord[];
  unreadCount: number;
  readFilter: NotificationReadFilter;
  categoryFilter: NotificationCategoryFilter;
  preferences: NotificationPreferences;
}

export type NotificationCenterAction =
  | {
      type: "snapshot";
      notifications: readonly NotificationRecord[];
      unreadCount: number;
    }
  | {
      type: "notificationCreated";
      notification: NotificationRecord;
      unreadCount?: number;
    }
  | {
      type: "notificationsChanged";
      unreadCount: number;
    }
  | {
      type: "notificationMarkedRead";
      id: string;
      readAtMs: number;
      unreadCount?: number;
    }
  | {
      type: "allNotificationsMarkedRead";
      readAtMs: number;
      unreadCount?: number;
    }
  | {
      type: "notificationDeleted";
      id: string;
      unreadCount?: number;
    }
  | {
      type: "notificationsCleared";
    }
  | {
      type: "notificationPreferencesUpdated";
      preferences: NotificationPreferences;
    }
  | {
      type: "readFilterChanged";
      filter: NotificationReadFilter;
    }
  | {
      type: "categoryFilterChanged";
      filter: NotificationCategoryFilter;
    };

function normalizeCount(count: number | undefined): number {
  if (count === undefined || !Number.isFinite(count)) return 0;
  return Math.max(0, Math.floor(count));
}

/** Creates a fresh Notification Center state with all Tier-1 switches enabled. */
export function createNotificationCenterState(
  overrides: Partial<NotificationCenterState> = {}
): NotificationCenterState {
  return {
    items: overrides.items
      ? normalizeNotificationRecords(overrides.items)
      : [],
    unreadCount: normalizeCount(overrides.unreadCount),
    readFilter: overrides.readFilter ?? "all",
    categoryFilter: overrides.categoryFilter ?? "all",
    preferences: overrides.preferences
      ? { ...overrides.preferences }
      : defaultNotificationPreferences(),
  };
}

/** Pure Notification Center reducer covering snapshots, live events, and CRUD. */
export function notificationCenterReducer(
  state: NotificationCenterState,
  action: NotificationCenterAction
): NotificationCenterState {
  switch (action.type) {
    case "snapshot":
      return {
        ...state,
        items: normalizeNotificationRecords(action.notifications),
        unreadCount: normalizeCount(action.unreadCount),
      };

    case "notificationCreated": {
      const record = action.notification;
      const existing = state.items.find((item) => item.id === record.id);
      let nextUnread = state.unreadCount;
      if (existing && existing.readAtMs == null) {
        nextUnread = Math.max(0, nextUnread - 1);
      }
      if (record.readAtMs == null) {
        nextUnread += 1;
      }

      const remaining = state.items.filter((item) => item.id !== record.id);
      const combined = normalizeNotificationRecords(
        [record, ...remaining],
        Number.POSITIVE_INFINITY
      );
      for (const pruned of combined.slice(MAX_NOTIFICATION_RECORDS)) {
        if (pruned.readAtMs == null) {
          nextUnread = Math.max(0, nextUnread - 1);
        }
      }
      const items = combined.slice(0, MAX_NOTIFICATION_RECORDS);
      return {
        ...state,
        items,
        unreadCount:
          action.unreadCount !== undefined
            ? normalizeCount(action.unreadCount)
            : nextUnread,
      };
    }

    case "notificationsChanged":
      return {
        ...state,
        unreadCount: normalizeCount(action.unreadCount),
      };

    case "notificationMarkedRead": {
      const id = action.id.trim();
      let marked = false;
      let items = state.items;
      if (id.length > 0) {
        let found = false;
        const updated = state.items.map((item) => {
          if (item.id !== id) return item;
          found = true;
          if (item.readAtMs != null) return item;
          marked = true;
          return { ...item, readAtMs: action.readAtMs };
        });
        if (found) items = updated;
      }
      let unreadCount = state.unreadCount;
      if (action.unreadCount !== undefined) {
        unreadCount = normalizeCount(action.unreadCount);
      } else if (marked) {
        unreadCount = Math.max(0, unreadCount - 1);
      }
      return { ...state, items, unreadCount };
    }

    case "allNotificationsMarkedRead": {
      const items = state.items.map((item) =>
        item.readAtMs == null
          ? { ...item, readAtMs: action.readAtMs }
          : item
      );
      return {
        ...state,
        items,
        unreadCount:
          action.unreadCount !== undefined
            ? normalizeCount(action.unreadCount)
            : 0,
      };
    }

    case "notificationDeleted": {
      const id = action.id.trim();
      const removed =
        id.length > 0
          ? state.items.find((item) => item.id === id)
          : undefined;
      const items = removed
        ? state.items.filter((item) => item.id !== id)
        : state.items;
      let unreadCount = state.unreadCount;
      if (action.unreadCount !== undefined) {
        unreadCount = normalizeCount(action.unreadCount);
      } else if (removed && removed.readAtMs == null) {
        unreadCount = Math.max(0, unreadCount - 1);
      }
      return { ...state, items, unreadCount };
    }

    case "notificationsCleared":
      return { ...state, items: [], unreadCount: 0 };

    case "notificationPreferencesUpdated":
      return { ...state, preferences: { ...action.preferences } };

    case "readFilterChanged":
      return { ...state, readFilter: action.filter };

    case "categoryFilterChanged":
      return { ...state, categoryFilter: action.filter };
  }
}
