import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type FormEvent,
} from "react";
import {
  dropGitStash,
  formatApiError,
  listGitStashes,
  popGitStash,
  pushGitStash,
} from "../api";
import {
  buildStashPushInput,
  canConfirmStashDrop,
  stashDropPrompt,
  stashEntryShortOid,
  stashEntrySummary,
  stashPushOutcomeMessage,
} from "../lib/gitStash";
import { formatGitRelativeTime } from "../lib/gitPanel";
import type { StashEntry } from "../types";

interface GitStashTabProps {
  projectId: string | null;
  refreshSignal?: number;
  onStateChanged?: () => void | Promise<void>;
}

export function GitStashTab({
  projectId,
  refreshSignal = 0,
  onStateChanged,
}: GitStashTabProps) {
  const [entries, setEntries] = useState<StashEntry[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [actionStatus, setActionStatus] = useState<string | null>(null);
  const [busyKey, setBusyKey] = useState<string | null>(null);

  const [message, setMessage] = useState("");
  const [includeUntracked, setIncludeUntracked] = useState(false);

  const [popTarget, setPopTarget] = useState<StashEntry | null>(null);
  const [popError, setPopError] = useState<string | null>(null);

  const [dropTarget, setDropTarget] = useState<StashEntry | null>(null);
  const [dropConfirmed, setDropConfirmed] = useState(false);
  const [dropError, setDropError] = useState<string | null>(null);

  const loadSeqRef = useRef(0);
  const lastRefreshRef = useRef(refreshSignal);

  const loadStashes = useCallback(
    async (pid: string | null, showLoading: boolean) => {
      const seq = ++loadSeqRef.current;
      if (!pid) {
        setEntries([]);
        setLoadError(null);
        setLoading(false);
        return;
      }
      if (showLoading) setLoading(true);
      setLoadError(null);
      try {
        const list = await listGitStashes(pid);
        if (seq !== loadSeqRef.current) return;
        setEntries(list);
      } catch (err) {
        if (seq !== loadSeqRef.current) return;
        setLoadError(
          formatApiError(err, "Unable to load stashes for this project.")
        );
      } finally {
        if (seq === loadSeqRef.current) setLoading(false);
      }
    },
    []
  );

  useEffect(() => {
    setEntries([]);
    setMessage("");
    setIncludeUntracked(false);
    setActionError(null);
    setActionStatus(null);
    setBusyKey(null);
    setPopTarget(null);
    setPopError(null);
    setDropTarget(null);
    setDropConfirmed(false);
    setDropError(null);
    void loadStashes(projectId, true);
  }, [projectId, loadStashes]);

  useEffect(() => {
    if (refreshSignal === lastRefreshRef.current) return;
    lastRefreshRef.current = refreshSignal;
    void loadStashes(projectId, false);
  }, [refreshSignal, projectId, loadStashes]);

  const notifyStateChanged = useCallback(() => {
    if (onStateChanged) void Promise.resolve(onStateChanged());
  }, [onStateChanged]);

  const busy = busyKey !== null;

  const closePop = () => {
    setPopTarget(null);
    setPopError(null);
  };

  const closeDrop = () => {
    setDropTarget(null);
    setDropConfirmed(false);
    setDropError(null);
  };

  const handlePush = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!projectId || busy) return;
    setBusyKey("push");
    setActionError(null);
    setActionStatus(null);
    try {
      const result = await pushGitStash(
        projectId,
        buildStashPushInput(message, includeUntracked)
      );
      const outcome = stashPushOutcomeMessage(
        result.saved,
        result.stash?.reference
      );
      if (result.saved) setMessage("");
      await loadStashes(projectId, false);
      setActionStatus(outcome.message);
      if (result.saved) notifyStateChanged();
    } catch (err) {
      setActionError(formatApiError(err, "Unable to stash changes."));
    } finally {
      setBusyKey(null);
    }
  };

  const handleConfirmPop = async () => {
    if (!projectId || !popTarget || busy) return;
    const reference = popTarget.reference;
    setBusyKey("pop");
    setPopError(null);
    setActionError(null);
    setActionStatus(null);
    try {
      await popGitStash(projectId, reference);
      closePop();
      await loadStashes(projectId, false);
      setActionStatus(`Popped ${reference}.`);
      notifyStateChanged();
    } catch (err) {
      setPopError(formatApiError(err, "Unable to pop stash."));
    } finally {
      setBusyKey(null);
    }
  };

  const handleConfirmDrop = async () => {
    if (!projectId || !dropTarget || busy) return;
    if (!canConfirmStashDrop(dropConfirmed, busy)) return;
    const reference = dropTarget.reference;
    setBusyKey("drop");
    setDropError(null);
    setActionError(null);
    setActionStatus(null);
    try {
      await dropGitStash(projectId, reference);
      closeDrop();
      await loadStashes(projectId, false);
      setActionStatus(`Dropped ${reference}.`);
      notifyStateChanged();
    } catch (err) {
      setDropError(formatApiError(err, "Unable to drop stash."));
    } finally {
      setBusyKey(null);
    }
  };

  if (!projectId) {
    return (
      <div className="git-stash-view">
        <div className="empty-state">
          <p className="empty-state-title">Select a project</p>
          <p className="empty-state-desc">
            Choose a project above to manage its Git stashes.
          </p>
        </div>
      </div>
    );
  }

  return (
    <div className="git-stash-view">
      <div className="git-stash-scroll">
        <form
          className="git-stash-push-card"
          onSubmit={(event) => void handlePush(event)}
        >
          <div className="git-stash-push-head">
            <strong>Stash changes</strong>
            <span className="git-muted-small">git stash push</span>
          </div>
          <label className="git-filter-field">
            <span className="git-filter-label">Message (optional)</span>
            <input
              type="text"
              className="text-input"
              placeholder="WIP on feature..."
              value={message}
              disabled={busy}
              onChange={(event) => setMessage(event.target.value)}
            />
          </label>
          <label className="checkbox-row git-stash-untracked">
            <input
              type="checkbox"
              checked={includeUntracked}
              disabled={busy}
              onChange={(event) => setIncludeUntracked(event.target.checked)}
            />
            <span>Include untracked files (-u)</span>
          </label>
          <div className="git-stash-push-actions">
            <button
              type="submit"
              className="btn btn--primary btn--sm"
              disabled={busy || loading}
            >
              {busyKey === "push" ? "Stashing..." : "Stash changes"}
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
        {loadError && entries.length > 0 && (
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

        <div className="git-stash-list-head">
          <div>
            <strong>Stashes</strong>
            <span className="git-changes-count">{entries.length}</span>
          </div>
          <button
            type="button"
            className="ghost-btn small"
            disabled={loading || busy}
            onClick={() => void loadStashes(projectId, true)}
          >
            ↻ Refresh
          </button>
        </div>

        {loading && entries.length === 0 ? (
          <div className="empty-state git-graph-empty">
            <p className="empty-state-title">Loading stashes...</p>
          </div>
        ) : loadError && entries.length === 0 ? (
          <div className="empty-state git-graph-empty">
            <p className="empty-state-title">Unable to load stashes</p>
            <p className="empty-state-desc">{loadError}</p>
            <button
              type="button"
              className="btn btn--sm"
              onClick={() => void loadStashes(projectId, true)}
            >
              Retry
            </button>
          </div>
        ) : entries.length === 0 ? (
          <div className="empty-state git-graph-empty">
            <p className="empty-state-title">No stashes saved</p>
            <p className="empty-state-desc">
              Stash working-tree changes to save them for later.
            </p>
          </div>
        ) : (
          <div className="git-stash-list">
            {entries.map((entry) => {
              const relative = formatGitRelativeTime(entry.timestamp);
              return (
                <div key={entry.reference} className="git-stash-row">
                  <div className="git-stash-info">
                    <div className="git-stash-top">
                      <span className="git-stash-ref">
                        {entry.reference}
                      </span>
                      {entry.branch && (
                        <span className="git-stash-branch">
                          {entry.branch}
                        </span>
                      )}
                      <span className="git-stash-sha">
                        {stashEntryShortOid(entry.oid)}
                      </span>
                    </div>
                    <div className="git-stash-message">
                      {entry.message || "(no message)"}
                    </div>
                    <div className="git-stash-date">
                      {entry.date}
                      {relative ? ` · ${relative}` : ""}
                    </div>
                  </div>
                  <div className="git-stash-actions">
                    <button
                      type="button"
                      className="ghost-btn small"
                      disabled={busy}
                      onClick={() => {
                        setPopError(null);
                        setPopTarget(entry);
                      }}
                    >
                      Pop
                    </button>
                    <button
                      type="button"
                      className="ghost-btn small danger"
                      disabled={busy}
                      onClick={() => {
                        setDropConfirmed(false);
                        setDropError(null);
                        setDropTarget(entry);
                      }}
                    >
                      Drop
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>

      {popTarget && (
        <div
          className="modal-backdrop"
          onClick={() => {
            if (!busy) closePop();
          }}
        >
          <div className="modal-card" onClick={(e) => e.stopPropagation()}>
            <div className="modal-header">
              <strong>Pop stash?</strong>
              <button
                type="button"
                className="ghost-btn small"
                disabled={busy}
                onClick={closePop}
                aria-label="Close pop dialog"
              >
                ✕
              </button>
            </div>
            <div className="modal-body">
              <div>{stashEntrySummary(popTarget)}</div>
              <div className="git-muted-small">
                Applies the stash to the working tree. If there are conflicts,
                the stash is kept.
              </div>
              {popError && <div className="git-inline-error">{popError}</div>}
            </div>
            <div className="modal-footer">
              <button
                type="button"
                className="ghost-btn"
                disabled={busy}
                onClick={closePop}
              >
                Cancel
              </button>
              <button
                type="button"
                className="btn btn--primary"
                disabled={busy}
                onClick={() => void handleConfirmPop()}
              >
                {busyKey === "pop" ? "Popping..." : "Pop stash"}
              </button>
            </div>
          </div>
        </div>
      )}

      {dropTarget && (
        <div
          className="modal-backdrop"
          onClick={() => {
            if (!busy) closeDrop();
          }}
        >
          <div className="modal-card" onClick={(e) => e.stopPropagation()}>
            <div className="modal-header">
              <strong>Drop stash?</strong>
              <button
                type="button"
                className="ghost-btn small"
                disabled={busy}
                onClick={closeDrop}
                aria-label="Close drop dialog"
              >
                ✕
              </button>
            </div>
            <div className="modal-body">
              <div>{stashDropPrompt(dropTarget)}</div>
              <div className="git-muted-small">
                {stashEntrySummary(dropTarget)} ·{" "}
                {stashEntryShortOid(dropTarget.oid)}
              </div>
              <label className="checkbox-row git-force-delete-check">
                <input
                  type="checkbox"
                  checked={dropConfirmed}
                  disabled={busy}
                  onChange={(event) => {
                    setDropConfirmed(event.target.checked);
                    if (dropError) setDropError(null);
                  }}
                />
                <span>I confirm dropping this stash entry permanently</span>
              </label>
              {dropError && <div className="git-inline-error">{dropError}</div>}
            </div>
            <div className="modal-footer">
              <button
                type="button"
                className="ghost-btn"
                disabled={busy}
                onClick={closeDrop}
              >
                Cancel
              </button>
              <button
                type="button"
                className="btn btn--danger"
                disabled={!canConfirmStashDrop(dropConfirmed, busy)}
                onClick={() => void handleConfirmDrop()}
              >
                {busyKey === "drop" ? "Dropping..." : "Drop stash"}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
