import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
} from "react";
import {
  createGitBranch,
  deleteGitBranch,
  formatApiError,
  listGitBranches,
  pushGitStash,
  renameGitBranch,
  switchGitBranch,
} from "../api";
import {
  buildStashAndSwitchMessage,
  canConfirmForceDelete,
  canDeleteGitBranch,
  deleteBranchForceFlag,
  filterGitBranches,
  groupGitBranches,
  isUnmergedDeleteError,
  validateBranchNameInput,
  validateBranchRename,
} from "../lib/gitBranches";
import {
  formatAheadBehindBadge,
  formatDirtyTreeSummary,
  formatShortSha,
} from "../lib/gitPanel";
import type { BranchInfo, DirtyWorkingTree } from "../types";

interface GitBranchesTabProps {
  projectId: string | null;
  refreshSignal?: number;
  onStateChanged?: () => void | Promise<void>;
}

export function GitBranchesTab({
  projectId,
  refreshSignal = 0,
  onStateChanged,
}: GitBranchesTabProps) {
  const [branches, setBranches] = useState<BranchInfo[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [filter, setFilter] = useState("");

  const [newBranchName, setNewBranchName] = useState("");
  const [newBranchStartPoint, setNewBranchStartPoint] = useState("");
  const [createError, setCreateError] = useState<string | null>(null);

  const [actionError, setActionError] = useState<string | null>(null);
  const [actionStatus, setActionStatus] = useState<string | null>(null);
  const [busyKey, setBusyKey] = useState<string | null>(null);

  const [dirtyPrompt, setDirtyPrompt] = useState<DirtyWorkingTree | null>(
    null
  );

  const [renameTarget, setRenameTarget] = useState<BranchInfo | null>(null);
  const [renameInput, setRenameInput] = useState("");
  const [renameError, setRenameError] = useState<string | null>(null);

  const [deleteTarget, setDeleteTarget] = useState<BranchInfo | null>(null);
  const [deleteForce, setDeleteForce] = useState(false);
  const [deleteReason, setDeleteReason] = useState<string | null>(null);
  const [deleteForceConfirmed, setDeleteForceConfirmed] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);

  const loadSeqRef = useRef(0);
  const lastRefreshRef = useRef(refreshSignal);

  const loadBranches = useCallback(
    async (pid: string | null, showLoading: boolean) => {
      const seq = ++loadSeqRef.current;
      if (!pid) {
        setBranches([]);
        setLoadError(null);
        setLoading(false);
        return;
      }
      if (showLoading) setLoading(true);
      setLoadError(null);
      try {
        const list = await listGitBranches(pid);
        if (seq !== loadSeqRef.current) return;
        setBranches(list);
      } catch (err) {
        if (seq !== loadSeqRef.current) return;
        setLoadError(
          formatApiError(err, "Unable to load branches for this project.")
        );
      } finally {
        if (seq === loadSeqRef.current) setLoading(false);
      }
    },
    []
  );

  useEffect(() => {
    setBranches([]);
    setFilter("");
    setNewBranchName("");
    setNewBranchStartPoint("");
    setCreateError(null);
    setActionError(null);
    setActionStatus(null);
    setBusyKey(null);
    setDirtyPrompt(null);
    setRenameTarget(null);
    setRenameInput("");
    setRenameError(null);
    setDeleteTarget(null);
    setDeleteForce(false);
    setDeleteReason(null);
    setDeleteForceConfirmed(false);
    setDeleteError(null);
    void loadBranches(projectId, true);
  }, [projectId, loadBranches]);

  useEffect(() => {
    if (refreshSignal === lastRefreshRef.current) return;
    lastRefreshRef.current = refreshSignal;
    void loadBranches(projectId, false);
  }, [refreshSignal, projectId, loadBranches]);

  const notifyStateChanged = useCallback(() => {
    if (onStateChanged) void Promise.resolve(onStateChanged());
  }, [onStateChanged]);

  const filteredBranches = useMemo(
    () => filterGitBranches(branches, filter),
    [branches, filter]
  );
  const grouped = useMemo(
    () => groupGitBranches(filteredBranches),
    [filteredBranches]
  );

  const busy = busyKey !== null;

  const closeRename = () => {
    setRenameTarget(null);
    setRenameInput("");
    setRenameError(null);
  };

  const closeDelete = () => {
    setDeleteTarget(null);
    setDeleteForce(false);
    setDeleteReason(null);
    setDeleteForceConfirmed(false);
    setDeleteError(null);
  };

  const handleCreate = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!projectId || busy) return;
    const nameError = validateBranchNameInput(newBranchName);
    if (nameError) {
      setCreateError(nameError);
      return;
    }
    const trimmed = newBranchName.trim();
    const startPoint = newBranchStartPoint.trim();
    setBusyKey("create");
    setCreateError(null);
    setActionError(null);
    setActionStatus(null);
    try {
      const created = await createGitBranch(projectId, {
        name: trimmed,
        ...(startPoint ? { startPoint } : {}),
      });
      setNewBranchName("");
      setNewBranchStartPoint("");
      await loadBranches(projectId, false);
      setActionStatus(`Created branch ${created.name}.`);
      notifyStateChanged();
    } catch (err) {
      setCreateError(formatApiError(err, "Unable to create branch."));
    } finally {
      setBusyKey(null);
    }
  };

  const handleSwitch = async (branch: BranchInfo) => {
    if (!projectId || busy || branch.isRemote || branch.isCurrent) return;
    setBusyKey(`switch:${branch.name}`);
    setActionError(null);
    setActionStatus(null);
    setDirtyPrompt(null);
    try {
      const result = await switchGitBranch(projectId, branch.name);
      if (result.status === "dirtyTree") {
        setDirtyPrompt(result.dirty);
        return;
      }
      await loadBranches(projectId, false);
      setActionStatus(`Switched to ${result.branch}.`);
      notifyStateChanged();
    } catch (err) {
      setActionError(formatApiError(err, "Unable to switch branches."));
    } finally {
      setBusyKey(null);
    }
  };

  const handleStashAndSwitch = async () => {
    if (!projectId || busy || !dirtyPrompt) return;
    const target = dirtyPrompt.targetBranch;
    setBusyKey("dirty-switch");
    setActionError(null);
    setActionStatus(null);
    try {
      const stashResult = await pushGitStash(projectId, {
        message: buildStashAndSwitchMessage(target),
        includeUntracked: true,
      });
      const result = await switchGitBranch(projectId, target);
      if (result.status === "dirtyTree") {
        setDirtyPrompt(result.dirty);
        setActionError("Working tree is still dirty after stashing.");
        return;
      }
      setDirtyPrompt(null);
      await loadBranches(projectId, false);
      setActionStatus(
        stashResult.saved
          ? `Stashed changes and switched to ${result.branch}.`
          : `Switched to ${result.branch}.`
      );
      notifyStateChanged();
    } catch (err) {
      setActionError(
        formatApiError(err, "Unable to stash changes and switch branches.")
      );
    } finally {
      setBusyKey(null);
    }
  };

  const handleOpenRename = (branch: BranchInfo) => {
    if (busy || branch.isRemote) return;
    setActionError(null);
    setRenameTarget(branch);
    setRenameInput(branch.name);
    setRenameError(null);
  };

  const handleRenameSubmit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!projectId || !renameTarget || busy) return;
    const validation = validateBranchRename(
      renameTarget.name,
      renameInput
    );
    if (validation) {
      setRenameError(validation);
      return;
    }
    const oldName = renameTarget.name;
    const newName = renameInput.trim();
    setBusyKey("rename");
    setRenameError(null);
    setActionError(null);
    setActionStatus(null);
    try {
      const renamed = await renameGitBranch(projectId, { oldName, newName });
      closeRename();
      await loadBranches(projectId, false);
      setActionStatus(`Renamed ${oldName} to ${renamed.name}.`);
      notifyStateChanged();
    } catch (err) {
      setRenameError(formatApiError(err, "Unable to rename branch."));
    } finally {
      setBusyKey(null);
    }
  };

  const handleOpenDelete = (branch: BranchInfo) => {
    if (busy) return;
    const guard = canDeleteGitBranch(branch);
    if (!guard.allowed) {
      setActionError(guard.reason);
      return;
    }
    setActionError(null);
    setDeleteTarget(branch);
    setDeleteForce(false);
    setDeleteReason(null);
    setDeleteForceConfirmed(false);
    setDeleteError(null);
  };

  const handleConfirmDelete = async () => {
    if (!projectId || !deleteTarget || busy) return;
    const guard = canDeleteGitBranch(deleteTarget);
    if (!guard.allowed) {
      setDeleteError(guard.reason);
      return;
    }
    const force =
      deleteBranchForceFlag(deleteForce, deleteForceConfirmed) === "-D";
    if (
      deleteForce &&
      !canConfirmForceDelete(deleteForce, deleteForceConfirmed, busy)
    ) {
      return;
    }
    const name = deleteTarget.name;
    setBusyKey("delete-branch");
    setDeleteError(null);
    setActionError(null);
    setActionStatus(null);
    try {
      await deleteGitBranch(projectId, { name, force });
      closeDelete();
      await loadBranches(projectId, false);
      setActionStatus(
        force
          ? `Force-deleted branch ${name} (-D).`
          : `Deleted branch ${name}.`
      );
      notifyStateChanged();
    } catch (err) {
      const message = formatApiError(err, "Unable to delete branch.");
      if (!force && isUnmergedDeleteError(message)) {
        setDeleteForce(true);
        setDeleteReason(message);
        setDeleteForceConfirmed(false);
      } else {
        setDeleteError(message);
      }
    } finally {
      setBusyKey(null);
    }
  };

  if (!projectId) {
    return (
      <div className="git-branches-view">
        <div className="empty-state">
          <p className="empty-state-title">Select a project</p>
          <p className="empty-state-desc">
            Choose a project above to manage its Git branches.
          </p>
        </div>
      </div>
    );
  }

  const renderBranchGroup = (title: string, list: BranchInfo[]) => (
    <section className="git-branch-group">
      <div className="git-branch-group-head">
        <span>{title}</span>
        <span className="git-changes-count">{list.length}</span>
      </div>
      {list.length === 0 ? (
        <div className="git-branch-group-empty">
          {filter.trim() ? "No matching branches." : "No branches."}
        </div>
      ) : (
        <div className="git-branch-list">
          {list.map((branch) => {
            const aheadBehind = formatAheadBehindBadge(
              branch.aheadBehind.ahead,
              branch.aheadBehind.behind
            );
            const deleteGuard = canDeleteGitBranch(branch);
            const rowBusy = busy || loading;
            return (
              <div
                key={`${branch.isRemote ? "remote" : "local"}:${branch.name}`}
                className={`git-branch-row${branch.isCurrent ? " is-current" : ""}`}
              >
                <div className="git-branch-info">
                  <div className="git-branch-name-line">
                    <span className="git-branch-name">{branch.name}</span>
                    {branch.isCurrent && (
                      <span className="git-branch-badge git-branch-badge--current">
                        Current
                      </span>
                    )}
                    {branch.isProtected && (
                      <span className="git-branch-badge git-branch-badge--protected">
                        Protected
                      </span>
                    )}
                    {branch.isRemote && (
                      <span className="git-branch-badge">Remote</span>
                    )}
                  </div>
                  {(branch.upstream || aheadBehind) && (
                    <div className="git-branch-upstream">
                      {branch.upstream && <span>→ {branch.upstream}</span>}
                      {aheadBehind && (
                        <span className="git-ahead-behind">
                          {aheadBehind}
                        </span>
                      )}
                    </div>
                  )}
                  <div className="git-branch-commit">
                    <span className="git-branch-sha">
                      {formatShortSha(branch.lastCommitOid)}
                    </span>
                    <span className="git-branch-subject">
                      {branch.lastCommitSubject || "(no commit subject)"}
                    </span>
                  </div>
                </div>
                {!branch.isRemote && (
                  <div className="git-branch-actions">
                    {!branch.isCurrent && (
                      <button
                        type="button"
                        className="ghost-btn small"
                        disabled={rowBusy}
                        onClick={() => void handleSwitch(branch)}
                      >
                        {busyKey === `switch:${branch.name}`
                          ? "Switching..."
                          : "Switch"}
                      </button>
                    )}
                    <button
                      type="button"
                      className="ghost-btn small"
                      disabled={rowBusy}
                      onClick={() => handleOpenRename(branch)}
                    >
                      Rename
                    </button>
                    <button
                      type="button"
                      className={`ghost-btn small${
                        branch.isCurrent ? "" : " danger"
                      }`}
                      disabled={rowBusy || !deleteGuard.allowed}
                      title={deleteGuard.reason ?? "Delete local branch (-d)"}
                      onClick={() => handleOpenDelete(branch)}
                    >
                      Delete
                    </button>
                  </div>
                )}
              </div>
            );
          })}
        </div>
      )}
    </section>
  );

  return (
    <div className="git-branches-view">
      <div className="git-branches-scroll">
        <form
          className="git-branch-create-card"
          onSubmit={(event) => void handleCreate(event)}
        >
          <div className="git-branch-create-head">
            <strong>New branch</strong>
            <span className="git-muted-small">git branch</span>
          </div>
          <div className="git-branch-create-row">
            <label className="git-filter-field git-branch-create-name">
              <span className="git-filter-label">Branch name</span>
              <input
                type="text"
                className="text-input"
                placeholder="feature/my-change"
                value={newBranchName}
                disabled={busy}
                onChange={(event) => {
                  setNewBranchName(event.target.value);
                  if (createError) setCreateError(null);
                }}
              />
            </label>
            <label className="git-filter-field git-branch-create-start">
              <span className="git-filter-label">Start point (optional)</span>
              <input
                type="text"
                className="text-input"
                placeholder="HEAD, branch, tag, SHA..."
                value={newBranchStartPoint}
                disabled={busy}
                onChange={(event) =>
                  setNewBranchStartPoint(event.target.value)
                }
              />
            </label>
          </div>
          {createError && (
            <div className="git-inline-error">{createError}</div>
          )}
          <div className="git-branch-create-actions">
            <button
              type="submit"
              className="btn btn--primary btn--sm"
              disabled={busy || newBranchName.trim().length === 0}
            >
              {busyKey === "create" ? "Creating..." : "Create branch"}
            </button>
          </div>
        </form>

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
        {loadError && branches.length > 0 && (
          <div className="banner banner--error git-changes-banner">
            <span>{loadError}</span>
            <button
              type="button"
              className="banner-dismiss"
              aria-label="Dismiss load error"
              onClick={() => setLoadError(null)}
            >
              ×
            </button>
          </div>
        )}

        {dirtyPrompt && (
          <div className="git-dirty-prompt" role="alert">
            <div className="git-dirty-prompt-text">
              <strong>{formatDirtyTreeSummary(dirtyPrompt)}</strong>
              <span>
                The stash includes tracked changes and untracked files, then
                switches to{" "}
                <code>{dirtyPrompt.targetBranch}</code>.
              </span>
            </div>
            <div className="git-dirty-prompt-actions">
              <button
                type="button"
                className="ghost-btn small"
                disabled={busy}
                onClick={() => setDirtyPrompt(null)}
              >
                Cancel
              </button>
              <button
                type="button"
                className="btn btn--primary btn--sm"
                disabled={busy}
                onClick={() => void handleStashAndSwitch()}
              >
                {busyKey === "dirty-switch"
                  ? "Stashing..."
                  : "Stash & switch"}
              </button>
            </div>
          </div>
        )}

        <div className="git-branch-filter-row">
          <label className="git-filter-field">
            <span className="git-filter-label">Filter branches</span>
            <input
              type="search"
              className="text-input"
              placeholder="Filter local and remote branches..."
              value={filter}
              onChange={(event) => setFilter(event.target.value)}
            />
          </label>
          <button
            type="button"
            className="ghost-btn"
            disabled={loading || busy}
            onClick={() => void loadBranches(projectId, true)}
          >
            ↻ Refresh
          </button>
        </div>

        {loading && branches.length === 0 ? (
          <div className="empty-state git-graph-empty">
            <p className="empty-state-title">Loading branches...</p>
          </div>
        ) : loadError && branches.length === 0 ? (
          <div className="empty-state git-graph-empty">
            <p className="empty-state-title">Unable to load branches</p>
            <p className="empty-state-desc">{loadError}</p>
            <button
              type="button"
              className="btn btn--sm"
              onClick={() => void loadBranches(projectId, true)}
            >
              Retry
            </button>
          </div>
        ) : (
          <div className="git-branches-groups">
            {renderBranchGroup("Local branches", grouped.local)}
            {renderBranchGroup("Remote branches", grouped.remote)}
          </div>
        )}
      </div>

      {renameTarget && (
        <div
          className="modal-backdrop"
          onClick={() => {
            if (!busy) closeRename();
          }}
        >
          <div className="modal-card" onClick={(e) => e.stopPropagation()}>
            <div className="modal-header">
              <strong>Rename branch</strong>
              <button
                type="button"
                className="ghost-btn small"
                disabled={busy}
                onClick={closeRename}
                aria-label="Close rename dialog"
              >
                ✕
              </button>
            </div>
            <form onSubmit={(event) => void handleRenameSubmit(event)}>
              <div className="modal-body">
                <div className="git-modal-label">
                  Current branch: <code>{renameTarget.name}</code>
                </div>
                <label className="git-filter-field">
                  <span className="git-filter-label">New branch name</span>
                  <input
                    type="text"
                    className="text-input"
                    value={renameInput}
                    autoFocus
                    disabled={busy}
                    onChange={(event) => {
                      setRenameInput(event.target.value);
                      if (renameError) setRenameError(null);
                    }}
                  />
                </label>
                {renameError && (
                  <div className="git-inline-error">{renameError}</div>
                )}
                <div className="git-muted-small">
                  Renames the local branch with <code>git branch -m</code>.
                  References are not pushed automatically.
                </div>
              </div>
              <div className="modal-footer">
                <button
                  type="button"
                  className="ghost-btn"
                  disabled={busy}
                  onClick={closeRename}
                >
                  Cancel
                </button>
                <button
                  type="submit"
                  className="btn btn--primary"
                  disabled={busy}
                >
                  {busyKey === "rename" ? "Renaming..." : "Rename"}
                </button>
              </div>
            </form>
          </div>
        </div>
      )}

      {deleteTarget && (
        <div
          className="modal-backdrop"
          onClick={() => {
            if (!busy) closeDelete();
          }}
        >
          <div className="modal-card" onClick={(e) => e.stopPropagation()}>
            <div className="modal-header">
              <strong>
                {deleteForce
                  ? "Force delete branch?"
                  : "Delete local branch?"}
              </strong>
              <button
                type="button"
                className="ghost-btn small"
                disabled={busy}
                onClick={closeDelete}
                aria-label="Close delete dialog"
              >
                ✕
              </button>
            </div>
            <div className="modal-body">
              {!deleteForce ? (
                <>
                  <div>
                    Delete <code>{deleteTarget.name}</code> using{" "}
                    <code>git branch -d</code>?
                  </div>
                  <div className="git-muted-small">
                    Safe delete refuses to remove branches that are not fully
                    merged. The current branch cannot be deleted.
                  </div>
                  {deleteTarget.isProtected && (
                    <div className="git-inline-note git-inline-note--warn">
                      <code>{deleteTarget.name}</code> is a protected branch.
                    </div>
                  )}
                </>
              ) : (
                <>
                  <div className="git-inline-error">
                    Branch <code>{deleteTarget.name}</code> is not fully merged.
                  </div>
                  {deleteReason && (
                    <pre className="git-delete-reason">{deleteReason}</pre>
                  )}
                  <div className="git-muted-small">
                    Force delete with <code>-D</code> permanently removes the
                    branch and its unmerged commits. This cannot be undone.
                  </div>
                  <label className="checkbox-row git-force-delete-check">
                    <input
                      type="checkbox"
                      checked={deleteForceConfirmed}
                      disabled={busy}
                      onChange={(event) =>
                        setDeleteForceConfirmed(event.target.checked)
                      }
                    />
                    <span>
                      I confirm permanent deletion of unmerged commits (-D)
                    </span>
                  </label>
                </>
              )}
              {deleteError && (
                <div className="git-inline-error">{deleteError}</div>
              )}
            </div>
            <div className="modal-footer">
              <button
                type="button"
                className="ghost-btn"
                disabled={busy}
                onClick={closeDelete}
              >
                Cancel
              </button>
              <button
                type="button"
                className="btn btn--danger"
                disabled={
                  busy ||
                  (deleteForce &&
                    !canConfirmForceDelete(
                      deleteForce,
                      deleteForceConfirmed,
                      busy
                    ))
                }
                onClick={() => void handleConfirmDelete()}
              >
                {busyKey === "delete-branch"
                  ? "Deleting..."
                  : deleteForce
                    ? "Force delete (-D)"
                    : "Delete (-d)"}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
