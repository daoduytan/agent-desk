import { useCallback, useEffect, useMemo, useState } from "react";
import {
  formatApiError,
  getSessionDiff,
  getSessionFileDiff,
  openInEditor,
} from "../api";
import type {
  DiffFileStatus,
  EditorsSnapshot,
  SessionDiffSummary,
  SessionFileDiff,
} from "../types";

interface DiffPanelProps {
  sessionId: string;
  refreshSignal: number;
  editors?: EditorsSnapshot | null;
  onOpenFile?: (path: string) => void;
}

type ScopeMode = "task" | "all";

interface FileDiffState {
  loading: boolean;
  error: string | null;
  data: SessionFileDiff | null;
}

function statusLetter(status: DiffFileStatus): string {
  switch (status) {
    case "modified":
      return "M";
    case "added":
      return "A";
    case "deleted":
      return "D";
    case "renamed":
      return "R";
    case "untracked":
      return "?";
  }
}

export function DiffPanel({
  sessionId,
  refreshSignal,
  editors,
  onOpenFile,
}: DiffPanelProps) {
  const [summary, setSummary] = useState<SessionDiffSummary | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [editorError, setEditorError] = useState<string | null>(null);
  const [scope, setScope] = useState<ScopeMode>("task");
  const [expandedPaths, setExpandedPaths] = useState<Record<string, boolean>>({});
  const [fileDiffs, setFileDiffs] = useState<Record<string, FileDiffState>>({});

  const canOpenInEditor =
    Boolean(editors?.localSupported) && (editors?.editors.length ?? 0) > 0;
  const defaultEditorSupportsLineJump = Boolean(
    canOpenInEditor &&
      editors?.editors.find((e) => e.id === editors.defaultEditor)
        ?.supportsLineJump
  );

  const handleOpenFileInEditor = async (relPath: string, line?: number) => {
    setEditorError(null);
    try {
      await openInEditor({
        targetType: "file",
        sessionId,
        path: relPath,
        line,
      });
    } catch (err) {
      setEditorError(formatApiError(err, "Unable to open file in editor."));
    }
  };

  const loadSummary = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const res = await getSessionDiff(sessionId);
      setSummary(res);
      setExpandedPaths({});
      setFileDiffs({});
      if (res.hasTaskFilter && res.files.some((f) => f.touchedByTask)) {
        setScope("task");
      } else {
        setScope("all");
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Unable to load Git Diff.");
    } finally {
      setLoading(false);
    }
  }, [sessionId]);

  useEffect(() => {
    void loadSummary();
  }, [loadSummary, refreshSignal]);

  const visibleFiles = useMemo(() => {
    if (!summary) return [];
    if (summary.hasTaskFilter && scope === "task") {
      return summary.files.filter((f) => f.touchedByTask);
    }
    return summary.files;
  }, [summary, scope]);

  const toggleFile = async (path: string) => {
    const nextOpen = !expandedPaths[path];
    setExpandedPaths((prev) => ({ ...prev, [path]: nextOpen }));

    if (!nextOpen) return;
    const existing = fileDiffs[path];
    if (existing && (existing.loading || existing.data)) return;

    setFileDiffs((prev) => ({
      ...prev,
      [path]: { loading: true, error: null, data: null },
    }));

    try {
      const diff = await getSessionFileDiff(sessionId, path);
      setFileDiffs((prev) => ({
        ...prev,
        [path]: { loading: false, error: null, data: diff },
      }));
    } catch (err) {
      setFileDiffs((prev) => ({
        ...prev,
        [path]: {
          loading: false,
          error: err instanceof Error ? err.message : "Unable to load file diff.",
          data: null,
        },
      }));
    }
  };

  if (loading && !summary) {
    return (
      <div className="empty-state">
        <p className="empty-state-title">Calculating Git Diff...</p>
      </div>
    );
  }

  if (error && !summary) {
    return (
      <div className="empty-state">
        <p className="empty-state-title">Unable to load Diff</p>
        <p className="empty-state-desc">{error}</p>
        <button type="button" className="btn btn--sm" onClick={loadSummary}>
          Retry
        </button>
      </div>
    );
  }

  if (!summary || !summary.isGitRepo) {
    return (
      <div className="empty-state">
        <p className="empty-state-title">Not a Git repository</p>
        <p className="empty-state-desc">
          This session&apos;s workspace directory has not been initialized as a Git repository.
        </p>
      </div>
    );
  }

  return (
    <div className="diff-panel">
      <div className="diff-toolbar">
        <div className="diff-stats">
          {summary.branch && <span>{summary.branch}</span>}
          <span>· {visibleFiles.length} file</span>
          <span className="stat-add">+{summary.totalAdditions}</span>
          <span className="stat-del">-{summary.totalDeletions}</span>
        </div>

        <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
          {summary.hasTaskFilter && (
            <div className="segmented" role="tablist" aria-label="Diff scope">
              <button
                type="button"
                className={`segmented-btn ${
                  scope === "task" ? "segmented-btn--active" : ""
                }`}
                onClick={() => setScope("task")}
              >
                This session
              </button>
              <button
                type="button"
                className={`segmented-btn ${
                  scope === "all" ? "segmented-btn--active" : ""
                }`}
                onClick={() => setScope("all")}
              >
                Whole repo
              </button>
            </div>
          )}
          <button
            type="button"
            className="btn btn--sm"
            onClick={loadSummary}
            disabled={loading}
          >
            {loading ? "..." : "↻"}
          </button>
        </div>
      </div>

      {summary.truncated && (
        <div className="banner banner--warn">
          <span>Diff file list was truncated because it exceeded the maximum limit.</span>
        </div>
      )}

      {editorError && (
        <div className="banner banner--error">
          <span>{editorError}</span>
          <button
            type="button"
            className="banner-dismiss"
            aria-label="Dismiss error"
            onClick={() => setEditorError(null)}
          >
            ×
          </button>
        </div>
      )}

      <div className="scroll-area">
        {visibleFiles.length === 0 ? (
          <div className="empty-state">
            <p className="empty-state-title">No changes</p>
            <p className="empty-state-desc">
              {summary.hasTaskFilter && scope === "task"
                ? "No files modified by this session yet. Try switching to Whole repo."
                : "Working tree is clean."}
            </p>
          </div>
        ) : (
          visibleFiles.map((file) => {
            const isOpen = Boolean(expandedPaths[file.path]);
            const fileState = fileDiffs[file.path];

            return (
              <div key={file.path} className="diff-file-card">
                <button
                  type="button"
                  className="diff-file-row"
                  onClick={() => void toggleFile(file.path)}
                  aria-expanded={isOpen}
                >
                  <span
                    className={`diff-status-badge diff-status-badge--${file.status}`}
                  >
                    {statusLetter(file.status)}
                  </span>
                  <span className="diff-file-path" title={file.path}>
                    {file.oldPath ? `${file.oldPath} → ${file.path}` : file.path}
                  </span>
                  <span className="diff-stats">
                    {file.isBinary ? (
                      <span>BIN</span>
                    ) : (
                      <>
                        {file.additions > 0 && (
                          <span className="stat-add">+{file.additions}</span>
                        )}
                        {file.deletions > 0 && (
                          <span className="stat-del">-{file.deletions}</span>
                        )}
                      </>
                    )}
                    {onOpenFile && !file.isBinary && file.status !== "deleted" && (
                      <button
                        type="button"
                        className="diff-open-btn"
                        title={`Open & review ${file.path}`}
                        onClick={(e) => {
                          e.stopPropagation();
                          onOpenFile(file.path);
                        }}
                      >
                        Open &amp; review
                      </button>
                    )}
                    {canOpenInEditor && file.status !== "deleted" && (
                      <button
                        type="button"
                        className="diff-open-btn"
                        title="Open file in editor"
                        onClick={(e) => {
                          e.stopPropagation();
                          void handleOpenFileInEditor(file.path);
                        }}
                      >
                        Open
                      </button>
                    )}
                    <span>{isOpen ? "▴" : "▾"}</span>
                  </span>
                </button>

                {isOpen && (
                  <div className="diff-hunks-wrap">
                    {fileState?.loading && (
                      <div className="diff-notice">Loading diff content...</div>
                    )}
                    {fileState?.error && (
                      <div className="diff-notice" style={{ color: "var(--status-negative-ink)" }}>
                        {fileState.error}
                      </div>
                    )}
                    {fileState?.data && fileState.data.isBinary && (
                      <div className="diff-notice">
                        Binary file — line-by-line diff is not available.
                      </div>
                    )}
                    {fileState?.data && !fileState.data.isBinary && (
                      <>
                        {fileState.data.truncated && (
                          <div className="diff-notice">
                            Diff content is too large and was truncated.
                          </div>
                        )}
                        {fileState.data.hunks.length === 0 ? (
                          <div className="diff-notice">
                            No content changes (permissions changed or empty file).
                          </div>
                        ) : (
                          fileState.data.hunks.map((hunk, hunkIdx) => (
                            <div key={`${file.path}-h-${hunkIdx}`}>
                              <div className="diff-hunk-header">{hunk.header}</div>
                              <table className="diff-table">
                                <tbody>
                                  {hunk.lines.map((line, lineIdx) => {
                                    const prefix =
                                      line.type === "add"
                                        ? "+"
                                        : line.type === "del"
                                          ? "-"
                                          : " ";
                                    return (
                                      <tr
                                        key={`${hunkIdx}-${lineIdx}`}
                                        className={`diff-line--${line.type}`}
                                      >
                                        <td className="diff-gutter">
                                          {line.oldLine > 0 ? line.oldLine : ""}
                                        </td>
                                        <td
                                          className={`diff-gutter ${
                                            defaultEditorSupportsLineJump &&
                                            file.status !== "deleted" &&
                                            line.newLine > 0
                                              ? "diff-gutter--jump"
                                              : ""
                                          }`}
                                          title={
                                            defaultEditorSupportsLineJump &&
                                            file.status !== "deleted" &&
                                            line.newLine > 0
                                              ? `Open line ${line.newLine} in editor`
                                              : undefined
                                          }
                                          onClick={
                                            defaultEditorSupportsLineJump &&
                                            file.status !== "deleted" &&
                                            line.newLine > 0
                                              ? () =>
                                                  void handleOpenFileInEditor(
                                                    file.path,
                                                    line.newLine
                                                  )
                                              : undefined
                                          }
                                        >
                                          {line.newLine > 0 ? line.newLine : ""}
                                        </td>
                                        <td className="diff-code">
                                          {prefix}
                                          {line.content}
                                        </td>
                                      </tr>
                                    );
                                  })}
                                </tbody>
                              </table>
                            </div>
                          ))
                        )}
                      </>
                    )}
                  </div>
                )}
              </div>
            );
          })
        )}
      </div>
    </div>
  );
}
