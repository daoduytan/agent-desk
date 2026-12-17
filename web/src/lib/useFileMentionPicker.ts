import { useCallback, useEffect, useRef, useState } from "react";
import { formatApiError, listWorkspaceFiles } from "../api.ts";
import type { WorkspaceFileEntry } from "../types.ts";
import {
  applyFileMentionSelection,
  extractActiveFileMentionQuery,
  type ActiveFileMentionQuery,
} from "./promptMentions.ts";

export interface UseFileMentionPickerOptions {
  /** Workspace path used for `@` file lookup (e.g. NewSessionSheet input). */
  workspacePath?: string;
  /** Session id used for `@` file lookup (chat/branch composers). */
  sessionId?: string;
  /** When false the picker never opens (e.g. workflow attachDraft conflict). */
  enabled?: boolean;
  onError?: (message: string) => void;
}

export interface FileMentionSelection {
  entry: WorkspaceFileEntry;
  text: string;
  cursor: number;
}

export interface UseFileMentionPickerResult {
  isOpen: boolean;
  query: ActiveFileMentionQuery | null;
  files: WorkspaceFileEntry[];
  truncated: boolean;
  loading: boolean;
  error: string | null;
  selectedIndex: number;
  selectedEntry: WorkspaceFileEntry | null;
  /** Recompute the active `@` query at `cursorPos` inside `text` and fetch matches. */
  syncCursor: (text: string, cursorPos: number) => void;
  dismiss: () => void;
  moveSelection: (delta: number) => void;
  /** Applies the highlighted entry; returns null when nothing is selected. */
  confirmSelection: (text: string) => FileMentionSelection | null;
  /** Handles picker keys; returns true when the key was consumed. */
  handleKeyDown: (key: string) => boolean;
}

const MENTION_FETCH_LIMIT = 20;
const MENTION_DEBOUNCE_MS = 150;

/**
 * Drives the `@` workspace-file mention popup for a composer textarea.
 * Call `syncCursor(text, textarea.selectionStart)` on change/select/keyup/click,
 * route `handleKeyDown` for ArrowUp/ArrowDown/Enter/Tab/Escape, and call
 * `confirmSelection(draft)` + `addWorkspaceFile(entry)` on confirm.
 */
export function useFileMentionPicker({
  workspacePath,
  sessionId,
  enabled = true,
  onError,
}: UseFileMentionPickerOptions): UseFileMentionPickerResult {
  const [query, setQuery] = useState<ActiveFileMentionQuery | null>(null);
  const [files, setFiles] = useState<WorkspaceFileEntry[]>([]);
  const [truncated, setTruncated] = useState(false);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [selectedIndex, setSelectedIndex] = useState(0);

  const seqRef = useRef(0);
  const timerRef = useRef<number | null>(null);
  const enabledRef = useRef(enabled);
  enabledRef.current = enabled;
  const workspacePathRef = useRef(workspacePath);
  workspacePathRef.current = workspacePath;
  const sessionIdRef = useRef(sessionId);
  sessionIdRef.current = sessionId;
  const onErrorRef = useRef(onError);
  onErrorRef.current = onError;

  const clearTimer = useCallback(() => {
    if (timerRef.current !== null) {
      window.clearTimeout(timerRef.current);
      timerRef.current = null;
    }
  }, []);

  const dismiss = useCallback(() => {
    seqRef.current += 1;
    clearTimer();
    setQuery(null);
    setFiles([]);
    setTruncated(false);
    setLoading(false);
    setError(null);
    setSelectedIndex(0);
  }, [clearTimer]);

  useEffect(() => {
    if (!enabled) {
      dismiss();
    }
  }, [enabled, dismiss]);

  useEffect(() => {
    return () => {
      seqRef.current += 1;
      clearTimer();
    };
  }, [clearTimer]);

  const syncCursor = useCallback(
    (text: string, cursorPos: number) => {
      if (!enabledRef.current) {
        dismiss();
        return;
      }
      const q = extractActiveFileMentionQuery(text, cursorPos);
      if (!q) {
        dismiss();
        return;
      }
      setQuery(q);
      setSelectedIndex(0);
      const seq = ++seqRef.current;
      setLoading(true);
      clearTimer();
      timerRef.current = window.setTimeout(() => {
        timerRef.current = null;
        const ws = workspacePathRef.current?.trim() ?? "";
        const sid = sessionIdRef.current?.trim() ?? "";
        if (!ws && !sid) {
          setFiles([]);
          setTruncated(false);
          setLoading(false);
          return;
        }
        void listWorkspaceFiles({
          workspacePath: ws || undefined,
          sessionId: sid || undefined,
          q: q.query,
          limit: MENTION_FETCH_LIMIT,
        })
          .then((res) => {
            if (seq !== seqRef.current) return;
            setFiles(Array.isArray(res.files) ? res.files : []);
            setTruncated(Boolean(res.truncated));
            setError(null);
          })
          .catch((err) => {
            if (seq !== seqRef.current) return;
            setFiles([]);
            setTruncated(false);
            const msg = formatApiError(err, "Không thể tải danh sách tệp.");
            setError(msg);
            onErrorRef.current?.(msg);
          })
          .finally(() => {
            if (seq === seqRef.current) {
              setLoading(false);
            }
          });
      }, MENTION_DEBOUNCE_MS);
    },
    [dismiss, clearTimer]
  );

  const moveSelection = useCallback(
    (delta: number) => {
      setSelectedIndex((prev) => {
        if (files.length === 0) return 0;
        const next = (prev + delta) % files.length;
        return next < 0 ? next + files.length : next;
      });
    },
    [files.length]
  );

  const selectedEntry =
    files.length > 0 ? (files[Math.min(selectedIndex, files.length - 1)] ?? null) : null;

  const confirmSelection = useCallback(
    (text: string): FileMentionSelection | null => {
      if (!query || !selectedEntry) return null;
      const applied = applyFileMentionSelection(text, query, selectedEntry.relPath);
      return { entry: selectedEntry, text: applied.text, cursor: applied.cursor };
    },
    [query, selectedEntry]
  );

  const handleKeyDown = useCallback(
    (key: string): boolean => {
      if (!query) return false;
      if (key === "Escape") {
        dismiss();
        return true;
      }
      if (key === "ArrowDown") {
        moveSelection(1);
        return true;
      }
      if (key === "ArrowUp") {
        moveSelection(-1);
        return true;
      }
      if (key === "Enter" || key === "Tab") {
        // Consume only when there is a selectable entry; otherwise let the
        // composer handle Enter/Tab normally.
        return Boolean(selectedEntry);
      }
      return false;
    },
    [query, dismiss, moveSelection, selectedEntry]
  );

  return {
    isOpen: query !== null,
    query,
    files,
    truncated,
    loading,
    error,
    selectedIndex: Math.min(selectedIndex, Math.max(0, files.length - 1)),
    selectedEntry,
    syncCursor,
    dismiss,
    moveSelection,
    confirmSelection,
    handleKeyDown,
  };
}
