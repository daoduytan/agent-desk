import { useCallback, useEffect, useState } from "react";
import {
  addGitAccount,
  addWatchedRepo,
  createRemoteRepo,
  deleteGitAccount,
  deleteWatchedRepo,
  formatApiError,
  listGitNamespaces,
  listRemoteRepos,
  updateGitAccount,
  updateWatchedRepo,
} from "../api";
import { isSafeExternalHttpUrl, providerDisplayName } from "../lib/gitforge";
import type {
  GitAccountPublic,
  GitNamespace,
  GitProvider,
  RemoteRepoCandidate,
  WatchedRepo,
} from "../types";

interface GitSettingsSectionProps {
  accounts: GitAccountPublic[];
  watchedRepos: WatchedRepo[];
  onChanged: () => Promise<void>;
}

export function GitSettingsSection({
  accounts,
  watchedRepos,
  onChanged,
}: GitSettingsSectionProps) {
  const [provider, setProvider] = useState<GitProvider>("github");
  const [label, setLabel] = useState("");
  const [baseUrl, setBaseUrl] = useState("");
  const [token, setToken] = useState("");

  const [editingAccountId, setEditingAccountId] = useState<string | null>(null);
  const [editLabel, setEditLabel] = useState("");
  const [editToken, setEditToken] = useState("");

  const [pickerAccountId, setPickerAccountId] = useState<string>("");
  const [repoQuery, setRepoQuery] = useState("");
  const [remoteRepos, setRemoteRepos] = useState<RemoteRepoCandidate[]>([]);
  const [loadingRemote, setLoadingRemote] = useState(false);

  const [showCreateRepo, setShowCreateRepo] = useState(false);
  const [namespaces, setNamespaces] = useState<GitNamespace[]>([]);
  const [loadingNamespaces, setLoadingNamespaces] = useState(false);
  const [createNamespace, setCreateNamespace] = useState("");
  const [createRepoName, setCreateRepoName] = useState("");
  const [createRepoDesc, setCreateRepoDesc] = useState("");
  const [createRepoPrivate, setCreateRepoPrivate] = useState(true);
  const [createRepoAutoInit, setCreateRepoAutoInit] = useState(false);
  const [createRepoWatch, setCreateRepoWatch] = useState(true);
  const [lastCreatedUrl, setLastCreatedUrl] = useState<string | null>(null);

  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  useEffect(() => {
    if (!pickerAccountId && accounts.length > 0) {
      setPickerAccountId(accounts[0].id);
    } else if (
      pickerAccountId &&
      !accounts.some((a) => a.id === pickerAccountId)
    ) {
      setPickerAccountId(accounts[0]?.id ?? "");
      setRemoteRepos([]);
    }
  }, [accounts, pickerAccountId]);

  const handleAddAccount = async () => {
    if (!token.trim()) {
      setError("Please enter a Personal Access Token (PAT).");
      return;
    }
    setBusy(true);
    setError(null);
    setNotice(null);
    const submittedToken = token.trim();
    try {
      const created = await addGitAccount({
        provider,
        label: label.trim(),
        baseUrl: baseUrl.trim() || undefined,
        token: submittedToken,
      });
      setToken("");
      setLabel("");
      setBaseUrl("");
      setNotice(
        `Connected ${providerDisplayName(created.provider)} (@${created.username}).`
      );
      await onChanged();
    } catch (err) {
      setToken("");
      setError(formatApiError(err, "Failed to connect Git account."));
    } finally {
      setBusy(false);
    }
  };

  const handleSaveEditAccount = async (accountId: string) => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const updated = await updateGitAccount(accountId, {
        label: editLabel.trim() || undefined,
        token: editToken.trim() || undefined,
      });
      setEditToken("");
      setEditingAccountId(null);
      setNotice(`Updated account "${updated.label}".`);
      await onChanged();
    } catch (err) {
      setEditToken("");
      setError(formatApiError(err, "Failed to update account."));
    } finally {
      setBusy(false);
    }
  };

  const handleDeleteAccount = async (acc: GitAccountPublic) => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await deleteGitAccount(acc.id);
      setNotice(`Deleted account "${acc.label}" and its watched repos.`);
      await onChanged();
    } catch (err) {
      setError(formatApiError(err, "Failed to delete account."));
    } finally {
      setBusy(false);
    }
  };

  const handleSearchRemoteRepos = useCallback(
    async (accId?: string) => {
      const targetId = accId ?? pickerAccountId;
      if (!targetId) return;
      setLoadingRemote(true);
      setError(null);
      try {
        const list = await listRemoteRepos(targetId, repoQuery);
        setRemoteRepos(list);
      } catch (err) {
        setError(formatApiError(err, "Failed to load repositories."));
      } finally {
        setLoadingRemote(false);
      }
    },
    [pickerAccountId, repoQuery]
  );

  const handleLoadNamespaces = useCallback(async (accId: string) => {
    if (!accId) return;
    setLoadingNamespaces(true);
    setError(null);
    try {
      const list = await listGitNamespaces(accId);
      setNamespaces(list);
    } catch (err) {
      setError(formatApiError(err, "Failed to load namespaces/orgs/groups."));
    } finally {
      setLoadingNamespaces(false);
    }
  }, []);

  const handleCreateRepo = async () => {
    if (!pickerAccountId) return;
    if (!createRepoName.trim()) {
      setError("Please enter a repository name.");
      return;
    }
    setBusy(true);
    setError(null);
    setNotice(null);
    setLastCreatedUrl(null);
    try {
      const created = await createRemoteRepo(pickerAccountId, {
        name: createRepoName.trim(),
        description: createRepoDesc.trim() || undefined,
        private: createRepoPrivate,
        namespace: createNamespace || undefined,
        autoInit: createRepoAutoInit,
        watch: createRepoWatch,
      });
      setCreateRepoName("");
      setCreateRepoDesc("");
      setLastCreatedUrl(
        created.webUrl && isSafeExternalHttpUrl(created.webUrl)
          ? created.webUrl
          : null
      );
      setNotice(
        created.watchedRepo
          ? `Created ${created.fullName} and started watching PRs/MRs.`
          : `Created ${created.fullName}.`
      );
      await onChanged();
    } catch (err) {
      setError(formatApiError(err, "Failed to create repository."));
    } finally {
      setBusy(false);
    }
  };

  const handleWatchRepo = async (fullName: string) => {
    if (!pickerAccountId) return;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await addWatchedRepo({
        accountId: pickerAccountId,
        fullName,
        notifyNewPr: true,
      });
      setNotice(`Now watching ${fullName}.`);
      await onChanged();
      setRemoteRepos((prev) =>
        prev.map((r) =>
          r.fullName.toLowerCase() === fullName.toLowerCase()
            ? { ...r, alreadyWatched: true }
            : r
        )
      );
    } catch (err) {
      setError(formatApiError(err, "Failed to watch repository."));
    } finally {
      setBusy(false);
    }
  };

  const handleToggleNotify = async (repo: WatchedRepo) => {
    setBusy(true);
    setError(null);
    try {
      await updateWatchedRepo(repo.id, !repo.notifyNewPr);
      await onChanged();
    } catch (err) {
      setError(formatApiError(err, "Failed to update notification setting."));
    } finally {
      setBusy(false);
    }
  };

  const handleRemoveRepo = async (repo: WatchedRepo) => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await deleteWatchedRepo(repo.id);
      setNotice(`Unwatched ${repo.fullName}.`);
      await onChanged();
    } catch (err) {
      setError(formatApiError(err, "Failed to unwatch repository."));
    } finally {
      setBusy(false);
    }
  };

  return (
    <section className="settings-section gitforge-settings">
      <div className="settings-section-title">GitHub &amp; GitLab (PR / MR)</div>
      <p className="settings-hint">
        Connect a Personal Access Token (PAT) stored locally on your Mac to view,
        approve, merge, cherry-pick PRs/MRs, and clone private repos. Tokens are
        never sent back to the browser.
      </p>

      {error && <div className="settings-error-banner">{error}</div>}
      {notice && <div className="settings-notice-banner">{notice}</div>}

      <div className="git-form-card">
        <div className="git-form-row">
          <div className="git-provider-toggle">
            <button
              type="button"
              className={`chip-btn${provider === "github" ? " active" : ""}`}
              onClick={() => setProvider("github")}
              disabled={busy}
            >
              GitHub
            </button>
            <button
              type="button"
              className={`chip-btn${provider === "gitlab" ? " active" : ""}`}
              onClick={() => setProvider("gitlab")}
              disabled={busy}
            >
              GitLab
            </button>
          </div>
        </div>
        <div className="git-form-row">
          <input
            type="text"
            className="text-input"
            placeholder="Display name (e.g. Personal GitHub, Work GitLab)"
            value={label}
            onChange={(e) => setLabel(e.target.value)}
            disabled={busy}
          />
        </div>
        <div className="git-form-row">
          <input
            type="url"
            className="text-input"
            placeholder={
              provider === "gitlab"
                ? "Base URL (defaults to https://gitlab.com or self-hosted URL)"
                : "Base URL (leave blank for github.com or GitHub Enterprise URL)"
            }
            value={baseUrl}
            onChange={(e) => setBaseUrl(e.target.value)}
            disabled={busy}
          />
        </div>
        <div className="git-form-row">
          <input
            type="password"
            className="text-input"
            placeholder={
              provider === "gitlab"
                ? "GitLab PAT (requires api scope)"
                : "GitHub PAT (Classic: repo, or Fine-grained PR/Contents/Checks)"
            }
            value={token}
            onChange={(e) => setToken(e.target.value)}
            autoComplete="off"
            disabled={busy}
          />
        </div>
        <button
          type="button"
          className="primary-btn"
          onClick={() => void handleAddAccount()}
          disabled={busy || !token.trim()}
        >
          {busy ? "Verifying..." : "Connect Account"}
        </button>
      </div>

      {accounts.length > 0 && (
        <div className="git-subblock">
          <div className="git-subblock-title">
            Connected Accounts ({accounts.length})
          </div>
          <div className="git-list">
            {accounts.map((acc) => {
              const isEditing = editingAccountId === acc.id;
              return (
                <div key={acc.id} className="git-list-item">
                  <div className="git-list-item-main">
                    <div className="git-list-item-title">
                      <span className={`git-provider-badge ${acc.provider}`}>
                        {providerDisplayName(acc.provider)}
                      </span>
                      <strong>{acc.label || acc.username}</strong>
                      <span className="git-muted">@{acc.username}</span>
                    </div>
                    <div className="git-muted-small">{acc.webUrl || acc.baseUrl}</div>
                    {acc.lastError && (
                      <div className="git-error-inline">Error: {acc.lastError}</div>
                    )}
                    {isEditing && (
                      <div className="git-inline-edit">
                        <input
                          type="text"
                          className="text-input"
                          placeholder="New label"
                          value={editLabel}
                          onChange={(e) => setEditLabel(e.target.value)}
                        />
                        <input
                          type="password"
                          className="text-input"
                          placeholder="New PAT (leave blank to keep current)"
                          value={editToken}
                          onChange={(e) => setEditToken(e.target.value)}
                          autoComplete="off"
                        />
                        <div className="git-inline-actions">
                          <button
                            type="button"
                            className="primary-btn small"
                            onClick={() => void handleSaveEditAccount(acc.id)}
                            disabled={busy}
                          >
                            Save
                          </button>
                          <button
                            type="button"
                            className="ghost-btn small"
                            onClick={() => {
                              setEditingAccountId(null);
                              setEditToken("");
                            }}
                          >
                            Cancel
                          </button>
                        </div>
                      </div>
                    )}
                  </div>
                  <div className="git-list-item-actions">
                    <button
                      type="button"
                      className="ghost-btn small"
                      onClick={() => {
                        setEditingAccountId(acc.id);
                        setEditLabel(acc.label);
                        setEditToken("");
                      }}
                      disabled={busy}
                    >
                      Edit
                    </button>
                    <button
                      type="button"
                      className="ghost-btn small danger"
                      onClick={() => void handleDeleteAccount(acc)}
                      disabled={busy}
                    >
                      Delete
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        </div>
      )}

      {accounts.length > 0 && (
        <div className="git-subblock">
          <div className="git-subblock-title">Find &amp; Watch Repositories</div>
          <div className="git-search-bar">
            <select
              className="select-input"
              value={pickerAccountId}
              onChange={(e) => {
                const nextId = e.target.value;
                setPickerAccountId(nextId);
                setRemoteRepos([]);
                setNamespaces([]);
                setCreateNamespace("");
                if (showCreateRepo && nextId) {
                  void handleLoadNamespaces(nextId);
                }
              }}
            >
              {accounts.map((acc) => (
                <option key={acc.id} value={acc.id}>
                  {providerDisplayName(acc.provider)} · {acc.label || acc.username}
                </option>
              ))}
            </select>
            <input
              type="text"
              className="text-input"
              placeholder="Filter repo name..."
              value={repoQuery}
              onChange={(e) => setRepoQuery(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") void handleSearchRemoteRepos();
              }}
            />
            <button
              type="button"
              className="ghost-btn"
              onClick={() => void handleSearchRemoteRepos()}
              disabled={loadingRemote || !pickerAccountId}
            >
              {loadingRemote ? "Loading..." : "Load repos"}
            </button>
            <button
              type="button"
              className="ghost-btn"
              onClick={() => {
                const next = !showCreateRepo;
                setShowCreateRepo(next);
                if (next && pickerAccountId && namespaces.length === 0) {
                  void handleLoadNamespaces(pickerAccountId);
                }
              }}
              disabled={!pickerAccountId}
            >
              {showCreateRepo ? "Close form" : "+ New Repo"}
            </button>
          </div>

          {showCreateRepo && (
            <div className="git-form-card">
              <div className="git-subblock-title">
                Create new repository{loadingNamespaces ? " (loading namespaces...)" : ""}
              </div>
              <div className="git-form-row">
                <select
                  className="select-input"
                  value={createNamespace}
                  onChange={(e) => setCreateNamespace(e.target.value)}
                  disabled={busy}
                >
                  <option value="">Default (Personal account)</option>
                  {namespaces.map((ns) => (
                    <option key={ns.id} value={ns.id}>
                      {ns.fullPath} ({ns.kind})
                    </option>
                  ))}
                </select>
              </div>
              <div className="git-form-row">
                <input
                  type="text"
                  className="text-input"
                  placeholder="Repository name (e.g. my-service)"
                  value={createRepoName}
                  onChange={(e) => setCreateRepoName(e.target.value)}
                  disabled={busy}
                />
              </div>
              <div className="git-form-row">
                <input
                  type="text"
                  className="text-input"
                  placeholder="Description (optional)"
                  value={createRepoDesc}
                  onChange={(e) => setCreateRepoDesc(e.target.value)}
                  disabled={busy}
                />
              </div>
              <div className="git-form-row">
                <label className="git-checkbox-label">
                  <input
                    type="checkbox"
                    checked={createRepoPrivate}
                    onChange={(e) => setCreateRepoPrivate(e.target.checked)}
                    disabled={busy}
                  />
                  Private
                </label>
                <label className="git-checkbox-label">
                  <input
                    type="checkbox"
                    checked={createRepoAutoInit}
                    onChange={(e) => setCreateRepoAutoInit(e.target.checked)}
                    disabled={busy}
                  />
                  Initialize README
                </label>
                <label className="git-checkbox-label">
                  <input
                    type="checkbox"
                    checked={createRepoWatch}
                    onChange={(e) => setCreateRepoWatch(e.target.checked)}
                    disabled={busy}
                  />
                  Auto-watch PR/MR
                </label>
              </div>
              <div className="git-inline-actions">
                <button
                  type="button"
                  className="primary-btn"
                  onClick={() => void handleCreateRepo()}
                  disabled={busy || !createRepoName.trim()}
                >
                  {busy ? "Creating..." : "Create Repository"}
                </button>
                {lastCreatedUrl && (
                  <a
                    href={lastCreatedUrl}
                    target="_blank"
                    rel="noreferrer"
                    className="ghost-btn small"
                  >
                    Open in browser
                  </a>
                )}
              </div>
            </div>
          )}

          {remoteRepos.length > 0 && (
            <div className="git-list compact">
              {remoteRepos.slice(0, 30).map((cand) => (
                <div key={cand.fullName} className="git-list-item">
                  <div className="git-list-item-main">
                    <div className="git-list-item-title">
                      <strong>{cand.fullName}</strong>
                      {cand.localProjectName && (
                        <span className="git-local-badge">
                          On Mac ({cand.localProjectName})
                        </span>
                      )}
                      {cand.private && <span className="git-muted-small">Private</span>}
                    </div>
                  </div>
                  <div className="git-list-item-actions">
                    {cand.alreadyWatched ? (
                      <span className="git-muted-small">Watching</span>
                    ) : (
                      <button
                        type="button"
                        className="primary-btn small"
                        onClick={() => void handleWatchRepo(cand.fullName)}
                        disabled={busy}
                      >
                        + Watch
                      </button>
                    )}
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>
      )}

      {watchedRepos.length > 0 && (
        <div className="git-subblock">
          <div className="git-subblock-title">
            Watched Repositories ({watchedRepos.length})
          </div>
          <div className="git-list">
            {watchedRepos.map((repo) => (
              <div key={repo.id} className="git-list-item">
                <div className="git-list-item-main">
                  <div className="git-list-item-title">
                    <span className={`git-provider-badge ${repo.provider}`}>
                      {providerDisplayName(repo.provider)}
                    </span>
                    <strong>{repo.fullName}</strong>
                    {(repo.openPrCount ?? 0) > 0 && (
                      <span className="badge-pill">{repo.openPrCount} open</span>
                    )}
                  </div>
                </div>
                <div className="git-list-item-actions">
                  <button
                    type="button"
                    className={`ghost-btn small${repo.notifyNewPr ? " active" : ""}`}
                    onClick={() => void handleToggleNotify(repo)}
                    disabled={busy}
                    title="Toggle Web Push for new PRs/MRs"
                  >
                    {repo.notifyNewPr ? "Push: On" : "Push: Off"}
                  </button>
                  <button
                    type="button"
                    className="ghost-btn small danger"
                    onClick={() => void handleRemoveRepo(repo)}
                    disabled={busy}
                  >
                    Remove
                  </button>
                </div>
              </div>
            ))}
          </div>
        </div>
      )}
    </section>
  );
}
