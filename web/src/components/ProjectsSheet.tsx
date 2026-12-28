import { useCallback, useEffect, useRef, useState } from "react";
import {
  cleanIdleProjects,
  cloneGitProject,
  createLocalProject,
  formatApiError,
  hideProject,
  importLocalProject,
  listFsDirs,
  openInEditor,
  openProjectFolder,
  refreshEditors,
  setDefaultEditor,
  unhideProject,
  unregisterProject,
  updateDefaultWorkspaceDir,
} from "../api";
import type {
  DirListing,
  EditorsSnapshot,
  GitAccountPublic,
  Project,
  ProjectCloneJob,
} from "../types";

type ProjectsTab = "import" | "create" | "clone" | "manage";

interface ProjectsSheetProps {
  open: boolean;
  projects: Project[];
  hiddenProjects: string[];
  defaultWorkspaceDir: string;
  cloneJobs: ProjectCloneJob[];
  gitAccounts: GitAccountPublic[];
  editors: EditorsSnapshot | null;
  onEditorsUpdated: (next: EditorsSnapshot) => void;
  onCloneJobsUpdated: (next: ProjectCloneJob[]) => void;
  onMetadataUpdated: () => Promise<void>;
  onClose: () => void;
}

export function ProjectsSheet({
  open,
  projects,
  hiddenProjects,
  defaultWorkspaceDir,
  cloneJobs,
  gitAccounts,
  editors,
  onEditorsUpdated,
  onCloneJobsUpdated,
  onMetadataUpdated,
  onClose,
}: ProjectsSheetProps) {
  const [tab, setTab] = useState<ProjectsTab>("import");
  const [listing, setListing] = useState<DirListing | null>(null);
  const [browsing, setBrowsing] = useState(false);

  const [createName, setCreateName] = useState("");
  const [createParentDir, setCreateParentDir] = useState("");
  const [createInitGit, setCreateInitGit] = useState(true);

  const [cloneUrl, setCloneUrl] = useState("");
  const [cloneParentDir, setCloneParentDir] = useState("");
  const [cloneFolderName, setCloneFolderName] = useState("");
  const [cloneAccountId, setCloneAccountId] = useState("");
  const [cloneToken, setCloneToken] = useState("");

  const [defaultWsDraft, setDefaultWsDraft] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const prevOpenRef = useRef(false);

  const loadDir = useCallback(async (targetPath?: string) => {
    setBrowsing(true);
    setError(null);
    try {
      const next = await listFsDirs(targetPath);
      setListing(next);
    } catch (err) {
      setError(formatApiError(err, "Unable to read directory listing."));
    } finally {
      setBrowsing(false);
    }
  }, []);

  useEffect(() => {
    const wasOpen = prevOpenRef.current;
    prevOpenRef.current = open;
    if (!open) {
      setCloneToken("");
      return;
    }
    if (wasOpen) return;
    setTab("import");
    setCreateName("");
    setCreateParentDir(defaultWorkspaceDir);
    setCreateInitGit(true);
    setCloneUrl("");
    setCloneParentDir(defaultWorkspaceDir);
    setCloneFolderName("");
    setCloneAccountId("");
    setCloneToken("");
    setDefaultWsDraft(defaultWorkspaceDir);
    setError(null);
    setNotice(null);
    void loadDir(defaultWorkspaceDir || undefined);
  }, [open, defaultWorkspaceDir, loadDir]);

  if (!open) return null;

  const canUseLocalEditors =
    Boolean(editors?.localSupported) && (editors?.editors.length ?? 0) > 0;

  const handleImport = async (path: string) => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const res = await importLocalProject(path);
      setNotice(`Added project "${res.project.name}".`);
      await onMetadataUpdated();
      await loadDir(listing?.path);
    } catch (err) {
      setError(formatApiError(err, "Unable to import project."));
    } finally {
      setBusy(false);
    }
  };

  const handleCreate = async () => {
    if (!createName.trim()) {
      setError("Please enter a project name.");
      return;
    }
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const res = await createLocalProject({
        name: createName.trim(),
        parentDir: createParentDir.trim(),
        initGit: createInitGit,
      });
      setCreateName("");
      setNotice(`Created project "${res.project.name}".`);
      await onMetadataUpdated();
    } catch (err) {
      setError(formatApiError(err, "Unable to create project."));
    } finally {
      setBusy(false);
    }
  };

  const handleClone = async () => {
    if (!cloneUrl.trim()) {
      setError("Please enter a Git URL.");
      return;
    }
    setBusy(true);
    setError(null);
    setNotice(null);
    const tokenValue = cloneToken.trim();
    try {
      const res = await cloneGitProject({
        url: cloneUrl.trim(),
        parentDir: cloneParentDir.trim(),
        folderName: cloneFolderName.trim() || undefined,
        token: tokenValue || undefined,
        gitAccountId: cloneAccountId || undefined,
      });
      setCloneToken("");
      setCloneUrl("");
      setCloneFolderName("");
      onCloneJobsUpdated([res.job, ...cloneJobs.filter((j) => j.id !== res.job.id)]);
      setNotice(`Started cloning ${res.job.remoteFullName}.`);
    } catch (err) {
      setCloneToken("");
      setError(formatApiError(err, "Unable to start clone."));
    } finally {
      setBusy(false);
    }
  };

  const handleSaveDefaultWs = async () => {
    if (!defaultWsDraft.trim()) return;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const res = await updateDefaultWorkspaceDir(defaultWsDraft.trim());
      setDefaultWsDraft(res.defaultWorkspaceDir);
      setNotice("Saved default workspace directory.");
      await onMetadataUpdated();
    } catch (err) {
      setError(formatApiError(err, "Unable to save default directory."));
    } finally {
      setBusy(false);
    }
  };

  const handleUnregister = async (proj: Project) => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await unregisterProject(proj.id);
      setNotice(`Unregistered "${proj.name}" (files on disk were kept).`);
      await onMetadataUpdated();
    } catch (err) {
      setError(formatApiError(err, "Unable to unregister project."));
    } finally {
      setBusy(false);
    }
  };

  const handleHide = async (proj: Project) => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await hideProject({ projectName: proj.name, workspacePath: proj.path });
      setNotice(`Hidden project "${proj.name}".`);
      await onMetadataUpdated();
    } catch (err) {
      setError(formatApiError(err, "Unable to hide project."));
    } finally {
      setBusy(false);
    }
  };

  const handleUnhide = async (key: string) => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await unhideProject({ projectName: key });
      setNotice(`Restored "${key}".`);
      await onMetadataUpdated();
    } catch (err) {
      setError(formatApiError(err, "Unable to restore project."));
    } finally {
      setBusy(false);
    }
  };

  const handleCleanIdle = async () => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const res = await cleanIdleProjects();
      setNotice(`Cleaned ${res.cleaned} idle items.`);
      await onMetadataUpdated();
    } catch (err) {
      setError(formatApiError(err, "Unable to clean idle projects."));
    } finally {
      setBusy(false);
    }
  };

  const handleRefreshEditors = async () => {
    setBusy(true);
    setError(null);
    try {
      const next = await refreshEditors();
      onEditorsUpdated(next);
      setNotice(`Found ${next.editors.length} installed editors.`);
    } catch (err) {
      setError(formatApiError(err, "Unable to scan editors."));
    } finally {
      setBusy(false);
    }
  };

  const handleSelectDefaultEditor = async (editorId: string) => {
    setBusy(true);
    setError(null);
    try {
      const next = await setDefaultEditor(editorId);
      onEditorsUpdated(next);
    } catch (err) {
      setError(formatApiError(err, "Unable to save default editor."));
    } finally {
      setBusy(false);
    }
  };

  const handleOpenEditor = async (proj: Project) => {
    setError(null);
    try {
      await openInEditor({ targetType: "project", workspacePath: proj.path });
    } catch (err) {
      setError(formatApiError(err, "Unable to open editor."));
    }
  };

  const handleOpenFinder = async (proj: Project) => {
    setError(null);
    try {
      await openProjectFolder({ workspacePath: proj.path });
    } catch (err) {
      setError(formatApiError(err, "Unable to open folder."));
    }
  };

  return (
    <div
      className="sheet-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Manage projects and editors"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="sheet-panel projects-sheet-panel">
        <div className="sheet-header">
          <h2 className="sheet-title">Projects</h2>
          <button
            type="button"
            className="icon-btn"
            aria-label="Close"
            onClick={onClose}
          >
            ×
          </button>
        </div>

        <div className="segmented projects-tabs" role="tablist">
          {(
            [
              ["import", "Import"],
              ["create", "Create"],
              ["clone", "Clone Git"],
              ["manage", "Manage"],
            ] as const
          ).map(([id, label]) => (
            <button
              key={id}
              type="button"
              role="tab"
              aria-selected={tab === id}
              className={`segmented-btn ${
                tab === id ? "segmented-btn--active" : ""
              }`}
              onClick={() => {
                setTab(id);
                setError(null);
              }}
            >
              {label}
            </button>
          ))}
        </div>

        {error && <div className="banner banner--error">{error}</div>}
        {notice && <div className="banner banner--info">{notice}</div>}

        <div className="sheet-body projects-sheet-body">
          {tab === "import" && (
            <div className="projects-section">
              <div className="projects-path-bar">
                <button
                  type="button"
                  className="btn btn--sm"
                  disabled={browsing || !listing?.parent}
                  onClick={() => void loadDir(listing?.parent)}
                >
                  ↑ Up
                </button>
                <span className="projects-path-text" title={listing?.path}>
                  {listing?.path || "Loading..."}
                </span>
                <button
                  type="button"
                  className="btn btn--sm"
                  disabled={busy || browsing || !listing?.parent || !listing?.path}
                  onClick={() => {
                    if (listing?.path) void handleImport(listing.path);
                  }}
                >
                  Import this folder
                </button>
                <button
                  type="button"
                  className="btn btn--sm"
                  disabled={browsing}
                  onClick={() => void loadDir(listing?.path)}
                >
                  ↻
                </button>
              </div>

              <div className="projects-dir-list">
                {browsing && !listing ? (
                  <p className="muted-text">Browsing directory...</p>
                ) : (listing?.entries.length ?? 0) === 0 ? (
                  <p className="muted-text">No subdirectories found.</p>
                ) : (
                  listing?.entries.map((entry) => (
                    <div key={entry.path} className="projects-dir-row">
                      <button
                        type="button"
                        className="projects-dir-open"
                        onClick={() => void loadDir(entry.path)}
                      >
                        <span>📁 {entry.name}</span>
                        {entry.isGitRepo && (
                          <span className="project-tag">git</span>
                        )}
                      </button>
                      <button
                        type="button"
                        className="btn btn--sm"
                        disabled={busy || entry.imported}
                        onClick={() => void handleImport(entry.path)}
                      >
                        {entry.imported ? "Added" : "Import"}
                      </button>
                    </div>
                  ))
                )}
              </div>
            </div>
          )}

          {tab === "create" && (
            <div className="projects-section">
              <label className="field-label" htmlFor="pm-create-name">
                Project name
              </label>
              <input
                id="pm-create-name"
                type="text"
                className="text-input"
                placeholder="my-awesome-app"
                value={createName}
                onChange={(e) => setCreateName(e.target.value)}
              />
              <label className="field-label" htmlFor="pm-create-parent">
                Parent directory
              </label>
              <input
                id="pm-create-parent"
                type="text"
                className="text-input"
                value={createParentDir}
                onChange={(e) => setCreateParentDir(e.target.value)}
              />
              <label className="projects-checkbox-row">
                <input
                  type="checkbox"
                  checked={createInitGit}
                  onChange={(e) => setCreateInitGit(e.target.checked)}
                />
                <span>Initialize Git repository (`git init`)</span>
              </label>
              <button
                type="button"
                className="btn btn--primary"
                disabled={busy || !createName.trim()}
                onClick={() => void handleCreate()}
              >
                {busy ? "Creating..." : "Create project"}
              </button>
            </div>
          )}

          {tab === "clone" && (
            <div className="projects-section">
              <label className="field-label" htmlFor="pm-clone-url">
                Git URL (HTTPS / SSH)
              </label>
              <input
                id="pm-clone-url"
                type="text"
                className="text-input"
                placeholder="https://github.com/owner/repo.git"
                value={cloneUrl}
                onChange={(e) => setCloneUrl(e.target.value)}
              />
              <label className="field-label" htmlFor="pm-clone-parent">
                Parent directory
              </label>
              <input
                id="pm-clone-parent"
                type="text"
                className="text-input"
                value={cloneParentDir}
                onChange={(e) => setCloneParentDir(e.target.value)}
              />
              <label className="field-label" htmlFor="pm-clone-folder">
                Folder name (optional)
              </label>
              <input
                id="pm-clone-folder"
                type="text"
                className="text-input"
                placeholder="Auto-inferred from repo name"
                value={cloneFolderName}
                onChange={(e) => setCloneFolderName(e.target.value)}
              />
              {gitAccounts.length > 0 && (
                <>
                  <label className="field-label" htmlFor="pm-clone-account">
                    Saved Git account (uses server-side PAT)
                  </label>
                  <select
                    id="pm-clone-account"
                    className="select-input"
                    value={cloneAccountId}
                    onChange={(e) => {
                      setCloneAccountId(e.target.value);
                      if (e.target.value) setCloneToken("");
                    }}
                  >
                    <option value="">None (public repo or enter PAT below)</option>
                    {gitAccounts.map((acc) => (
                      <option key={acc.id} value={acc.id}>
                        {acc.provider === "gitlab" ? "GitLab" : "GitHub"} ·{" "}
                        {acc.label || acc.username} (@{acc.username})
                      </option>
                    ))}
                  </select>
                </>
              )}
              <label className="field-label" htmlFor="pm-clone-token">
                {cloneAccountId
                  ? "Or override with a one-time PAT (optional)"
                  : "One-time Access Token / PAT (not saved to disk)"}
              </label>
              <input
                id="pm-clone-token"
                type="password"
                autoComplete="off"
                className="text-input"
                placeholder="ghp_... or glpat-..."
                value={cloneToken}
                onChange={(e) => setCloneToken(e.target.value)}
              />
              <button
                type="button"
                className="btn btn--primary"
                disabled={busy || !cloneUrl.trim()}
                onClick={() => void handleClone()}
              >
                {busy ? "Starting..." : "Start clone"}
              </button>

              {cloneJobs.length > 0 && (
                <div className="projects-clone-jobs">
                  <div className="field-label">Clone status</div>
                  {cloneJobs.map((job) => (
                    <div key={job.id} className="projects-clone-job-row">
                      <div className="projects-clone-job-meta">
                        <strong>{job.remoteFullName}</strong>
                        <span className="muted-text">{job.targetPath}</span>
                        {job.error && (
                          <span className="projects-clone-err">{job.error}</span>
                        )}
                      </div>
                      <span
                        className={`project-tag projects-clone-status--${job.status}`}
                      >
                        {job.status === "cloning"
                          ? "Cloning..."
                          : job.status === "done"
                            ? "Done"
                            : "Error"}
                      </span>
                    </div>
                  ))}
                </div>
              )}
            </div>
          )}

          {tab === "manage" && (
            <div className="projects-section">
              <div className="projects-manage-block">
                <label className="field-label" htmlFor="pm-default-ws">
                  Default workspace directory
                </label>
                <div className="projects-inline-row">
                  <input
                    id="pm-default-ws"
                    type="text"
                    className="text-input"
                    value={defaultWsDraft}
                    onChange={(e) => setDefaultWsDraft(e.target.value)}
                  />
                  <button
                    type="button"
                    className="btn btn--sm"
                    disabled={busy}
                    onClick={() => void handleSaveDefaultWs()}
                  >
                    Save
                  </button>
                </div>
              </div>

              {editors?.localSupported && (
                <div className="projects-manage-block">
                  <label className="field-label" htmlFor="pm-default-editor">
                    Default editor (host machine only)
                  </label>
                  <div className="projects-inline-row">
                    <select
                      id="pm-default-editor"
                      className="text-input"
                      value={editors.defaultEditor}
                      disabled={busy || editors.editors.length === 0}
                      onChange={(e) =>
                        void handleSelectDefaultEditor(e.target.value)
                      }
                    >
                      {editors.editors.length === 0 ? (
                        <option value="">No editor found</option>
                      ) : (
                        editors.editors.map((ed) => (
                          <option key={ed.id} value={ed.id}>
                            {ed.name}
                          </option>
                        ))
                      )}
                    </select>
                    <button
                      type="button"
                      className="btn btn--sm"
                      disabled={busy}
                      onClick={() => void handleRefreshEditors()}
                    >
                      ↻ Scan
                    </button>
                  </div>
                </div>
              )}

              <div className="projects-manage-header">
                <span className="field-label">
                  Projects ({projects.length})
                </span>
                <button
                  type="button"
                  className="btn btn--sm"
                  disabled={busy}
                  onClick={() => void handleCleanIdle()}
                >
                  Clean idle projects
                </button>
              </div>

              <div className="projects-list">
                {projects.length === 0 ? (
                  <p className="muted-text">No projects yet.</p>
                ) : (
                  projects.map((proj) => {
                    const isRegistered =
                      !proj.id.startsWith("inferred:") && proj.id.length > 0;
                    return (
                      <div key={proj.id || proj.name} className="projects-item-row">
                        <div className="projects-item-meta">
                          <strong>{proj.name}</strong>
                          <span className="muted-text" title={proj.path}>
                            {proj.path || "No path"}
                          </span>
                        </div>
                        <div className="projects-item-actions">
                          {canUseLocalEditors && proj.path && (
                            <>
                              <button
                                type="button"
                                className="btn btn--sm"
                                onClick={() => void handleOpenEditor(proj)}
                              >
                                Editor
                              </button>
                              <button
                                type="button"
                                className="btn btn--sm"
                                onClick={() => void handleOpenFinder(proj)}
                              >
                                Finder
                              </button>
                            </>
                          )}
                          {isRegistered && (
                            <button
                              type="button"
                              className="btn btn--sm"
                              disabled={busy}
                              onClick={() => void handleUnregister(proj)}
                            >
                              Remove
                            </button>
                          )}
                          <button
                            type="button"
                            className="btn btn--sm"
                            disabled={busy}
                            onClick={() => void handleHide(proj)}
                          >
                            Hide
                          </button>
                        </div>
                      </div>
                    );
                  })
                )}
              </div>

              {hiddenProjects.length > 0 && (
                <div className="projects-manage-block">
                  <div className="field-label">
                    Hidden projects ({hiddenProjects.length})
                  </div>
                  <div className="projects-hidden-list">
                    {hiddenProjects.map((key) => (
                      <div key={key} className="projects-hidden-row">
                        <span className="muted-text">{key}</span>
                        <button
                          type="button"
                          className="btn btn--sm"
                          disabled={busy}
                          onClick={() => void handleUnhide(key)}
                        >
                          Unhide
                        </button>
                      </div>
                    ))}
                  </div>
                </div>
              )}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
