import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  amendGitCommit,
  commitGitChanges,
  discardGitChanges,
  discardGitHunk,
  fetchGitRemote,
  formatApiError,
  getGitStatus,
  getProjectGitChanges,
  getProjectGitFileDiff,
  pullGit,
  pushGit,
  stageGitChanges,
  stageGitHunk,
  unstageGitChanges,
  unstageGitHunk,
} from "../api";
import {
  acknowledgeAmendPushed,
  acknowledgeProtectedBranch,
  amendPushedWarningMessage,
  canDiscardFile,
  canDiscardHunk,
  canStageFiles,
  canStageHunk,
  canSubmitCommitConfirmed,
  canUnstageFile,
  canUnstageHunk,
  changeStatusBadge,
  clearCommitFormDraft,
  createCommitFormState,
  discardFilePrompt,
  discardHunkPrompt,
  formatAmendOutcome,
  formatCommitOutcome,
  formatFetchOutcome,
  formatPullOutcome,
  formatPushOutcome,
  gitFileGroupLabel,
  groupGitFiles,
  needsAmendPushedConfirmation,
  needsAmendPushedWarning,
  needsProtectedBranchConfirmation,
  needsProtectedBranchWarning,
  protectedBranchWarningMessage,
  resolveFileGroup,
  setCommitFormAmend,
  setCommitFormMessage,
  syncCommitFormWithStatus,
  type CommitFormState,
  type GitFileGroup,
} from "../lib/gitChanges";
import {
  formatAheadBehindBadge,
  formatGitStatusSummary,
  formatShortSha,
} from "../lib/gitPanel";
import type {
  DiffFileSummary,
  DiffHunk,
  GitRepoStatus,
  SessionDiffSummary,
  SessionFileDiff,
} from "../types";

interface GitChangesViewProps {
  projectId: string | null;
  refreshSignal?: number;
  onStateChanged?: () => void | Promise<void>;
}

interface FileDiffState {
  loading: boolean;
  error: string | null;
  data: SessionFileDiff | null;
}

interface DiscardTarget {
  kind: "file" | "hunk";
  group: GitFileGroup;
  path: string;
  hunkIndex?: number;
  hunk?: DiffHunk;
}

function fileKey(group: GitFileGroup, path: string): string {
  return `${group}:${path}`;
}

function parseFileKey(key: string): { group: GitFileGroup; path: string } {
  const sep = key.indexOf(":");
  const group = (sep >= 0 ? key.slice(0, sep) : "unstaged") as GitFileGroup;
  const path = sep >= 0 ? key.slice(sep + 1) : key;
  return { group, path };
}

export function GitChangesView({
  projectId,
  refreshSignal = 0,
  onStateChanged,
}: GitChangesViewProps) {
  const [status, setStatus] = useState<GitRepoStatus | null>(null);
  const [summary, setSummary] = useState<SessionDiffSummary | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [actionStatus, setActionStatus] = useState<string | null>(null);
  const [form, setForm] = useState<CommitFormState>(() =>
    createCommitFormState()
  );
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [expandedKey, setExpandedKey] = useState<string | null>(null);
  const [fileDiffs, setFileDiffs] = useState<Record<string, FileDiffState>>(
    {}
  );
  const [discardTarget, setDiscardTarget] = useState<DiscardTarget | null>(
    null
  );
  const loadSeqRef = useRef(0);
  const lastRefreshRef = useRef(refreshSignal);

  const applyStatus = useCallback((nextStatus: GitRepoStatus) => {
    setStatus(nextStatus);
    setForm((prev) =>
      syncCommitFormWithStatus({ ...prev, error: null }, nextStatus)
    );
  }, []);

  const loadFileDiff = useCallback(
    async (pid: string, file: DiffFileSummary, group: GitFileGroup) => {
      const key = fileKey(group, file.path);
      setFileDiffs((prev) => ({
        ...prev,
        [key]: { loading: true, error: null, data: null },
      }));
      try {
        const data = await getProjectGitFileDiff(pid, file.path, {
          group,
          oldPath: file.oldPath || undefined,
        });
        setFileDiffs((prev) => ({
          ...prev,
          [key]: { loading: false, error: null, data },
        }));
      } catch (err) {
        setFileDiffs((prev) => ({
          ...prev,
          [key]: {
            loading: false,
            error: formatApiError(err, "Unable to load file diff."),
            data: null,
          },
        }));
      }
    },
    []
  );

  const loadAll = useCallback(
    async (pid: string | null, silent: boolean) => {
      const seq = ++loadSeqRef.current;
      if (!pid) {
        setStatus(null);
        setSummary(null);
        setError(null);
        setLoading(false);
        return;
      }
      if (!silent) setLoading(true);
      setError(null);
      try {
        const nextSummary = await getProjectGitChanges(pid);
        if (seq !== loadSeqRef.current) return;
        setSummary(nextSummary);
        if (!nextSummary.isGitRepo) {
          setStatus(null);
          setForm(createCommitFormState());
          return;
        }
        const nextStatus = await getGitStatus(pid);
        if (seq !== loadSeqRef.current) return;
        applyStatus(nextStatus);
      } catch (err) {
        if (seq !== loadSeqRef.current) return;
        setError(
          formatApiError(err, "Unable to load Git changes for this project.")
        );
      } finally {
        if (seq === loadSeqRef.current) setLoading(false);
      }
    },
    [applyStatus]
  );

  useEffect(() => {
    loadSeqRef.current += 1;
    setStatus(null);
    setSummary(null);
    setForm(createCommitFormState());
    setExpandedKey(null);
    setFileDiffs({});
    setActionError(null);
    setActionStatus(null);
    setDiscardTarget(null);
    setBusyKey(null);
    void loadAll(projectId, false);
  }, [projectId, loadAll]);

  useEffect(() => {
    if (refreshSignal === lastRefreshRef.current) return;
    lastRefreshRef.current = refreshSignal;
    void loadAll(projectId, true);
  }, [refreshSignal, projectId, loadAll]);

  const grouped = useMemo(
    () => groupGitFiles(summary?.files ?? []),
    [summary]
  );
  const stagedCount = grouped.staged.length;
  const hasChanges =
    grouped.staged.length + grouped.unstaged.length + grouped.untracked.length >
    0;

  const refreshAfterMutation = useCallback(
    async (pid: string) => {
      const nextSummary = await getProjectGitChanges(pid);
      setSummary(nextSummary);
      if (!nextSummary.isGitRepo) {
        setStatus(null);
        return;
      }
      const nextStatus = await getGitStatus(pid);
      applyStatus(nextStatus);

      if (!expandedKey) return;
      const { group, path } = parseFileKey(expandedKey);
      const nextFile = nextSummary.files.find(
        (file) => resolveFileGroup(file) === group && file.path === path
      );
      if (!nextFile) {
        setExpandedKey(null);
        setFileDiffs((prev) => {
          const next = { ...prev };
          delete next[expandedKey];
          return next;
        });
        return;
      }
      await loadFileDiff(pid, nextFile, group);
    },
    [applyStatus, expandedKey, loadFileDiff]
  );

  const notifyStateChanged = useCallback(() => {
    if (onStateChanged) void Promise.resolve(onStateChanged());
  }, [onStateChanged]);

  const runMutation = useCallback(
    async (
      pid: string,
      key: string,
      action: () => Promise<unknown>,
      successMessage: string
    ) => {
      setBusyKey(key);
      setActionError(null);
      setActionStatus(null);
      try {
        await action();
        await refreshAfterMutation(pid);
        setActionStatus(successMessage);
        notifyStateChanged();
      } catch (err) {
        setActionError(formatApiError(err, "Git operation failed."));
      } finally {
        setBusyKey(null);
      }
    },
    [notifyStateChanged, refreshAfterMutation]
  );

  const toggleFile = async (file: DiffFileSummary, group: GitFileGroup) => {
    const key = fileKey(group, file.path);
    if (expandedKey === key) {
      setExpandedKey(null);
      return;
    }
    setExpandedKey(key);
    const existing = fileDiffs[key];
    if (projectId && (!existing || (!existing.loading && !existing.data))) {
      await loadFileDiff(projectId, file, group);
    }
  };

  const handleStageFile = (file: DiffFileSummary, group: GitFileGroup) => {
    if (!projectId) return;
    void runMutation(
      projectId,
      `stage-file:${group}:${file.path}`,
      () => stageGitChanges(projectId, { path: file.path }),
      `Staged ${file.path}.`
    );
  };

  const handleUnstageFile = (file: DiffFileSummary, group: GitFileGroup) => {
    if (!projectId) return;
    void runMutation(
      projectId,
      `unstage-file:${group}:${file.path}`,
      () => unstageGitChanges(projectId, { path: file.path }),
      `Unstaged ${file.path}.`
    );
  };

  const handleStageAll = () => {
    if (!projectId) return;
    void runMutation(
      projectId,
      "stage-all",
      () => stageGitChanges(projectId, { all: true }),
      "Staged all changes."
    );
  };

  const handleUnstageAll = () => {
    if (!projectId) return;
    void runMutation(
      projectId,
      "unstage-all",
      () => unstageGitChanges(projectId, { all: true }),
      "Unstaged all changes."
    );
  };

  const handleStageHunk = (
    file: DiffFileSummary,
    group: GitFileGroup,
    hunk: DiffHunk,
    hunkIndex: number
  ) => {
    if (!projectId) return;
    void runMutation(
      projectId,
      `stage-hunk:${group}:${file.path}:${hunkIndex}`,
      () => stageGitHunk(projectId, file.path, hunk),
      `Staged hunk #${hunkIndex + 1} in ${file.path}.`
    );
  };

  const handleUnstageHunk = (
    file: DiffFileSummary,
    group: GitFileGroup,
    hunk: DiffHunk,
    hunkIndex: number
  ) => {
    if (!projectId) return;
    void runMutation(
      projectId,
      `unstage-hunk:${group}:${file.path}:${hunkIndex}`,
      () => unstageGitHunk(projectId, file.path, hunk),
      `Unstaged hunk #${hunkIndex + 1} in ${file.path}.`
    );
  };

  const handleConfirmDiscard = () => {
    if (!projectId || !discardTarget) return;
    const target = discardTarget;
    setDiscardTarget(null);
    if (target.kind === "file") {
      const message =
        target.group === "untracked"
          ? `Deleted ${target.path}.`
          : `Discarded changes in ${target.path}.`;
      void runMutation(
        projectId,
        `discard-file:${target.group}:${target.path}`,
        () => discardGitChanges(projectId, target.path),
        message
      );
      return;
    }
    if (!target.hunk) return;
    const hunkIndex = target.hunkIndex ?? 0;
    void runMutation(
      projectId,
      `discard-hunk:${target.group}:${target.path}:${hunkIndex}`,
      () => discardGitHunk(projectId, target.path, target.hunk!),
      `Discarded hunk #${hunkIndex + 1} in ${target.path}.`
    );
  };

  const handleAmendToggle = (checked: boolean) => {
    setActionError(null);
    setForm((prev) => setCommitFormAmend(prev, checked));
  };

  const handleCommit = async () => {
    if (!projectId) return;
    if (!canSubmitCommitConfirmed(form, stagedCount)) return;
    const pid = projectId;
    const trimmedMessage = form.message.trim();
    setBusyKey("commit");
    setActionError(null);
    setActionStatus(null);
    setForm((prev) => ({ ...prev, committing: true, error: null }));
    try {
      if (form.amend) {
        const outcome = await amendGitCommit(pid, trimmedMessage);
        await refreshAfterMutation(pid);
        const message = formatAmendOutcome(outcome);
        setForm((prev) => ({
          ...clearCommitFormDraft(prev),
          statusMessage: message,
        }));
        setActionStatus(message);
      } else {
        const outcome = await commitGitChanges(pid, trimmedMessage);
        await refreshAfterMutation(pid);
        const message = formatCommitOutcome(outcome);
        setForm((prev) => ({
          ...clearCommitFormDraft(prev),
          statusMessage: message,
        }));
        setActionStatus(message);
      }
      notifyStateChanged();
    } catch (err) {
      const message = formatApiError(err, "Commit failed.");
      setForm((prev) => ({
        ...prev,
        committing: false,
        pushing: false,
        pulling: false,
        fetching: false,
        error: message,
      }));
    } finally {
      setBusyKey(null);
    }
  };

  const handleRemoteAction = async (kind: "fetch" | "pull" | "push") => {
    if (!projectId) return;
    const pid = projectId;
    setBusyKey(kind);
    setActionError(null);
    setActionStatus(null);
    try {
      if (kind === "fetch") {
        const outcome = await fetchGitRemote(pid);
        await refreshAfterMutation(pid);
        setActionStatus(formatFetchOutcome(outcome));
      } else if (kind === "pull") {
        const outcome = await pullGit(pid);
        await refreshAfterMutation(pid);
        setActionStatus(formatPullOutcome(outcome));
      } else {
        const outcome = await pushGit(pid);
        await refreshAfterMutation(pid);
        setActionStatus(formatPushOutcome(outcome));
      }
      notifyStateChanged();
    } catch (err) {
      setActionError(
        formatApiError(
          err,
          kind === "fetch"
            ? "Fetch failed."
            : kind === "pull"
              ? "Pull failed."
              : "Push failed."
        )
      );
    } finally {
      setBusyKey(null);
    }
  };

  if (!projectId) {
    return (
      <div className="git-changes-view">
        <div className="empty-state">
          <p className="empty-state-title">Select a project</p>
          <p className="empty-state-desc">
            Choose a project above to review working-tree changes.
          </p>
        </div>
      </div>
    );
  }

  if (loading && !status) {
    return (
      <div className="git-changes-view">
        <div className="empty-state">
          <p className="empty-state-title">Loading Git changes...</p>
        </div>
      </div>
    );
  }

  if (error && !status) {
    return (
      <div className="git-changes-view">
        <div className="empty-state">
          <p className="empty-state-title">Unable to load Git changes</p>
          <p className="empty-state-desc">{error}</p>
          <button
            type="button"
            className="btn btn--sm"
            onClick={() => void loadAll(projectId, false)}
          >
            Retry
          </button>
        </div>
      </div>
    );
  }

  if (summary && !summary.isGitRepo) {
    return (
      <div className="git-changes-view">
        <div className="empty-state">
          <p className="empty-state-title">Not a Git repository</p>
          <p className="empty-state-desc">
            This project directory has not been initialized as a Git repository.
          </p>
        </div>
      </div>
    );
  }

  const busy = busyKey !== null;
  const branchLabel = status?.detachedHead
    ? "Detached HEAD"
    : status?.branch || "No branch";
  const aheadBehind = status
    ? formatAheadBehindBadge(
        status.aheadBehind.ahead,
        status.aheadBehind.behind
      )
    : null;
  const statusSummary = status
    ? formatGitStatusSummary(status)
    : "Clean";
  const unborn = status !== null && !form.hasHead;
  const protectedWarning = needsProtectedBranchWarning(form);
  const amendPushedWarning = needsAmendPushedWarning(form);
  const pushBlockedByProtected =
    protectedWarning && !form.protectedBranchAcknowledged;
  const canCommit = canSubmitCommitConfirmed(form, stagedCount) && !busy;
  const totalAdditions = summary?.totalAdditions ?? 0;
  const totalDeletions = summary?.totalDeletions ?? 0;

  const renderFileCard = (file: DiffFileSummary, group: GitFileGroup) => {
    const key = fileKey(group, file.path);
    const isOpen = expandedKey === key;
    const diffState = fileDiffs[key];

    return (
      <div key={key} className={`git-file-card${isOpen ? " is-open" : ""}`}>
        <div className="git-file-row">
          <button
            type="button"
            className="git-file-main"
            onClick={() => void toggleFile(file, group)}
            aria-expanded={isOpen}
          >
            <span
              className={`diff-status-badge diff-status-badge--${file.status}`}
            >
              {changeStatusBadge(file.status)}
            </span>
            <span className="git-file-path" title={file.path}>
              {file.oldPath ? `${file.oldPath} → ${file.path}` : file.path}
            </span>
            <span className="git-file-stats">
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
              <span className="git-file-chevron" aria-hidden="true">
                {isOpen ? "▴" : "▾"}
              </span>
            </span>
          </button>
          <div className="git-file-actions">
            {canStageFiles(group) && (
              <button
                type="button"
                className="ghost-btn small"
                disabled={busy}
                onClick={() => handleStageFile(file, group)}
              >
                Stage
              </button>
            )}
            {canUnstageFile(group) && (
              <button
                type="button"
                className="ghost-btn small"
                disabled={busy}
                onClick={() => handleUnstageFile(file, group)}
              >
                Unstage
              </button>
            )}
            {canDiscardFile(group) && (
              <button
                type="button"
                className="ghost-btn small danger"
                disabled={busy}
                onClick={() =>
                  setDiscardTarget({ kind: "file", group, path: file.path })
                }
              >
                Discard
              </button>
            )}
          </div>
        </div>

        {isOpen && (
          <div className="diff-hunks-wrap git-file-diff">
            {diffState?.loading && (
              <div className="diff-notice">Loading diff content...</div>
            )}
            {diffState?.error && (
              <div className="diff-notice git-diff-error">
                {diffState.error}
              </div>
            )}
            {diffState?.data?.isBinary && (
              <div className="diff-notice">
                Binary file — line-by-line diff is not available.
              </div>
            )}
            {diffState?.data && !diffState.data.isBinary && (
              <>
                {diffState.data.truncated && (
                  <div className="diff-notice">
                    Diff content is too large and was truncated.
                  </div>
                )}
                {diffState.data.hunks.length === 0 ? (
                  <div className="diff-notice">
                    No content changes (permissions changed or empty file).
                  </div>
                ) : (
                  diffState.data.hunks.map((hunk, hunkIdx) => {
                    const hunkBusy =
                      busyKey?.endsWith(`:${file.path}:${hunkIdx}`) === true;
                    return (
                      <div
                        key={`${key}-hunk-${hunkIdx}`}
                        className="git-hunk-card"
                      >
                        <div className="git-hunk-head">
                          <span className="diff-hunk-header">
                            {hunk.header}
                          </span>
                          <div className="git-hunk-actions">
                            {canStageHunk(group) && (
                              <button
                                type="button"
                                className="ghost-btn small"
                                disabled={busy}
                                onClick={() =>
                                  handleStageHunk(file, group, hunk, hunkIdx)
                                }
                              >
                                Stage hunk
                              </button>
                            )}
                            {canUnstageHunk(group) && (
                              <button
                                type="button"
                                className="ghost-btn small"
                                disabled={busy}
                                onClick={() =>
                                  handleUnstageHunk(
                                    file,
                                    group,
                                    hunk,
                                    hunkIdx
                                  )
                                }
                              >
                                Unstage hunk
                              </button>
                            )}
                            {canDiscardHunk(group) && (
                              <button
                                type="button"
                                className="ghost-btn small danger"
                                disabled={busy}
                                onClick={() =>
                                  setDiscardTarget({
                                    kind: "hunk",
                                    group,
                                    path: file.path,
                                    hunkIndex: hunkIdx,
                                    hunk,
                                  })
                                }
                              >
                                Discard hunk
                              </button>
                            )}
                            {hunkBusy && (
                              <span className="git-muted-small">Working...</span>
                            )}
                          </div>
                        </div>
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
                                  <td className="diff-gutter">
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
                    );
                  })
                )}
              </>
            )}
          </div>
        )}
      </div>
    );
  };

  const renderGroup = (group: GitFileGroup, files: DiffFileSummary[]) => {
    if (files.length === 0) return null;
    return (
      <section
        key={group}
        className="git-changes-section"
        aria-label={gitFileGroupLabel(group)}
      >
        <div className="git-changes-section-head">
          <span>{gitFileGroupLabel(group)}</span>
          <span className="git-changes-count">{files.length}</span>
        </div>
        <div className="git-changes-section-list">
          {files.map((file) => renderFileCard(file, group))}
        </div>
      </section>
    );
  };

  return (
    <div className="git-changes-view">
      <div className="git-changes-scroll">
        <section className="git-changes-summary-card">
          <div className="git-changes-summary-row">
            <span className="git-branch-pill">{branchLabel}</span>
            {status?.headOid && (
              <span className="git-sha-pill">
                {formatShortSha(status.headOid)}
              </span>
            )}
            {aheadBehind && (
              <span className="git-ahead-behind">{aheadBehind}</span>
            )}
            {status?.upstream && (
              <span className="git-upstream-label">{status.upstream}</span>
            )}
            {protectedWarning && (
              <span className="git-protected-pill">Protected branch</span>
            )}
          </div>
          <div className="git-changes-summary-meta">
            <span>{statusSummary}</span>
            {status?.detachedHead && <span>· detached HEAD</span>}
          </div>
          <div className="git-changes-remote-actions">
            <button
              type="button"
              className="btn btn--sm"
              disabled={!status || busy}
              title="git fetch --prune"
              onClick={() => void handleRemoteAction("fetch")}
            >
              {busyKey === "fetch" ? "Fetching..." : "Fetch --prune"}
            </button>
            <button
              type="button"
              className="btn btn--sm"
              disabled={!status || busy}
              title="git pull --ff-only"
              onClick={() => void handleRemoteAction("pull")}
            >
              {busyKey === "pull" ? "Pulling..." : "Pull --ff-only"}
            </button>
            <button
              type="button"
              className="btn btn--sm"
              disabled={!status || busy || pushBlockedByProtected}
              title={
                pushBlockedByProtected
                  ? "Confirm the protected-branch warning before pushing"
                  : "Safe push (never force-pushes)"
              }
              onClick={() => void handleRemoteAction("push")}
            >
              {busyKey === "push" ? "Pushing..." : "Push"}
            </button>
            <button
              type="button"
              className="btn btn--sm"
              disabled={busy}
              onClick={() => void loadAll(projectId, true)}
            >
              ↻ Refresh
            </button>
          </div>
        </section>

        {actionError && (
          <div className="banner banner--error git-changes-banner">
            <span>{actionError}</span>
            <button
              type="button"
              className="banner-dismiss"
              aria-label="Dismiss error"
              onClick={() => setActionError(null)}
            >
              ×
            </button>
          </div>
        )}
        {actionStatus && (
          <div className="banner banner--info git-changes-banner">
            <span>{actionStatus}</span>
            <button
              type="button"
              className="banner-dismiss"
              aria-label="Dismiss status"
              onClick={() => setActionStatus(null)}
            >
              ×
            </button>
          </div>
        )}

        {error && (
          <div className="banner banner--error git-changes-banner">
            <span>{error}</span>
            <button
              type="button"
              className="banner-dismiss"
              aria-label="Dismiss load error"
              onClick={() => setError(null)}
            >
              ×
            </button>
          </div>
        )}

        <section className="git-changes-commit-card" aria-label="Commit changes">
          <div className="git-changes-commit-head">
            <strong>Commit</strong>
            <span className="git-muted-small">
              {stagedCount} staged file{stagedCount === 1 ? "" : "s"}
            </span>
          </div>
          <textarea
            className="text-area git-commit-textarea"
            rows={3}
            placeholder={
              form.amend ? "Updated commit message" : "Commit message"
            }
            value={form.message}
            disabled={busy}
            onChange={(e) =>
              setForm((prev) => setCommitFormMessage(prev, e.target.value))
            }
          />
          <label className="checkbox-row git-amend-row">
            <input
              type="checkbox"
              checked={form.amend}
              disabled={busy}
              onChange={(e) => handleAmendToggle(e.target.checked)}
            />
            <span>Amend last commit</span>
          </label>
          {unborn && (
            <div className="git-inline-note git-inline-note--warn">
              HEAD is unborn — create the initial commit before amending.
            </div>
          )}
          {form.error && (
            <div className="banner banner--error git-changes-banner">
              <span>{form.error}</span>
            </div>
          )}
          {protectedWarning && (
            <div className="banner banner--warn git-changes-banner git-gate-banner">
              <div>{protectedBranchWarningMessage(form.branch)}</div>
              <label className="checkbox-row">
                <input
                  type="checkbox"
                  checked={form.protectedBranchAcknowledged}
                  disabled={busy}
                  onChange={(e) =>
                    setForm((prev) =>
                      acknowledgeProtectedBranch(prev, e.target.checked)
                    )
                  }
                />
                <span>
                  I understand I&apos;m committing/pushing directly to{" "}
                  <code>{form.branch || "main"}</code>.
                </span>
              </label>
            </div>
          )}
          {amendPushedWarning && (
            <div className="banner banner--warn git-changes-banner git-gate-banner">
              <div>{amendPushedWarningMessage()}</div>
              <label className="checkbox-row">
                <input
                  type="checkbox"
                  checked={form.amendPushedAcknowledged}
                  disabled={busy}
                  onChange={(e) =>
                    setForm((prev) =>
                      acknowledgeAmendPushed(prev, e.target.checked)
                    )
                  }
                />
                <span>I understand amending rewrites an already-pushed commit.</span>
              </label>
            </div>
          )}
          <div className="git-changes-commit-actions">
            <button
              type="button"
              className="btn btn--primary git-commit-submit"
              disabled={!canCommit}
              onClick={() => void handleCommit()}
            >
              {busyKey === "commit"
                ? form.amend
                  ? "Amending..."
                  : "Committing..."
                : form.amend
                  ? "Amend commit"
                  : "Commit"}
            </button>
            <span className="git-muted-small">
              {needsProtectedBranchConfirmation(form) && protectedWarning
                ? "Confirm protected-branch warning to continue."
                : needsAmendPushedConfirmation(form)
                  ? "Confirm the pushed-commit warning to amend."
                  : form.amend
                    ? "Amend works with 0 staged files for message-only changes."
                    : stagedCount === 0
                      ? "Stage at least one file to commit."
                      : form.message.trim().length === 0
                        ? "Enter a commit message."
                        : "Ready to commit."}
            </span>
          </div>
        </section>

        <div className="git-changes-file-toolbar">
          <div className="git-changes-file-stats">
            <span>
              {summary?.files.length ?? 0} file
              {(summary?.files.length ?? 0) === 1 ? "" : "s"}
            </span>
            {totalAdditions > 0 && (
              <span className="stat-add">+{totalAdditions}</span>
            )}
            {totalDeletions > 0 && (
              <span className="stat-del">-{totalDeletions}</span>
            )}
          </div>
          <div className="git-changes-file-actions">
            {grouped.staged.length > 0 && (
              <button
                type="button"
                className="ghost-btn small"
                disabled={busy}
                onClick={handleUnstageAll}
              >
                Unstage all
              </button>
            )}
            {grouped.unstaged.length + grouped.untracked.length > 0 && (
              <button
                type="button"
                className="ghost-btn small"
                disabled={busy}
                onClick={handleStageAll}
              >
                Stage all
              </button>
            )}
          </div>
        </div>

        {summary?.truncated && (
          <div className="banner banner--warn git-changes-banner">
            <span>
              The working-tree file list was truncated because it exceeded the
              maximum limit.
            </span>
          </div>
        )}

        {!hasChanges ? (
          <div className="empty-state git-changes-empty">
            <p className="empty-state-title">No changes</p>
            <p className="empty-state-desc">Working tree is clean.</p>
          </div>
        ) : (
          <div className="git-changes-sections">
            {renderGroup("staged", grouped.staged)}
            {renderGroup("unstaged", grouped.unstaged)}
            {renderGroup("untracked", grouped.untracked)}
          </div>
        )}
      </div>

      {discardTarget && (
        <div
          className="modal-backdrop"
          onClick={() => {
            if (!busy) setDiscardTarget(null);
          }}
        >
          <div className="modal-card" onClick={(e) => e.stopPropagation()}>
            <div className="modal-header">
              <strong>
                {discardTarget.kind === "hunk"
                  ? "Discard hunk?"
                  : discardTarget.group === "untracked"
                    ? "Delete untracked file?"
                    : "Discard changes?"}
              </strong>
              <button
                type="button"
                className="ghost-btn small"
                disabled={busy}
                onClick={() => setDiscardTarget(null)}
              >
                ✕
              </button>
            </div>
            <div className="modal-body">
              <div>
                {discardTarget.kind === "hunk"
                  ? discardHunkPrompt(
                      discardTarget.path,
                      discardTarget.hunkIndex ?? 0
                    )
                  : discardFilePrompt(discardTarget.group, discardTarget.path)}
              </div>
              <div className="git-muted-small">
                {discardTarget.kind === "hunk"
                  ? "Only this hunk is reverted from the working tree. Staged changes and other hunks stay intact."
                  : discardTarget.group === "untracked"
                    ? "This file will be removed from disk. This action cannot be undone."
                    : "Unstaged edits in this file will be reverted. This action cannot be undone."}
              </div>
            </div>
            <div className="modal-footer">
              <button
                type="button"
                className="ghost-btn"
                disabled={busy}
                onClick={() => setDiscardTarget(null)}
              >
                Cancel
              </button>
              <button
                type="button"
                className="btn btn--danger"
                disabled={busy}
                onClick={handleConfirmDiscard}
              >
                {discardTarget.kind === "hunk"
                  ? "Discard hunk"
                  : discardTarget.group === "untracked"
                    ? "Delete file"
                    : "Discard changes"}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
