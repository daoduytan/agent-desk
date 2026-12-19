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
      setError(formatApiError(err, "Không thể đọc danh sách thư mục."));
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
      setNotice(`Đã thêm dự án "${res.project.name}".`);
      await onMetadataUpdated();
      await loadDir(listing?.path);
    } catch (err) {
      setError(formatApiError(err, "Không thể import dự án."));
    } finally {
      setBusy(false);
    }
  };

  const handleCreate = async () => {
    if (!createName.trim()) {
      setError("Vui lòng nhập tên dự án.");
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
      setNotice(`Đã tạo dự án "${res.project.name}".`);
      await onMetadataUpdated();
    } catch (err) {
      setError(formatApiError(err, "Không thể tạo dự án."));
    } finally {
      setBusy(false);
    }
  };

  const handleClone = async () => {
    if (!cloneUrl.trim()) {
      setError("Vui lòng nhập Git URL.");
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
      setNotice(`Đã bắt đầu clone ${res.job.remoteFullName}.`);
    } catch (err) {
      setCloneToken("");
      setError(formatApiError(err, "Không thể bắt đầu clone."));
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
      setNotice("Đã lưu thư mục workspace mặc định.");
      await onMetadataUpdated();
    } catch (err) {
      setError(formatApiError(err, "Không thể lưu thư mục mặc định."));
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
      setNotice(`Đã gỡ đăng ký "${proj.name}" (không xóa file trên đĩa).`);
      await onMetadataUpdated();
    } catch (err) {
      setError(formatApiError(err, "Không thể gỡ đăng ký dự án."));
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
      setNotice(`Đã ẩn dự án "${proj.name}".`);
      await onMetadataUpdated();
    } catch (err) {
      setError(formatApiError(err, "Không thể ẩn dự án."));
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
      setNotice(`Đã khôi phục "${key}".`);
      await onMetadataUpdated();
    } catch (err) {
      setError(formatApiError(err, "Không thể khôi phục dự án."));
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
      setNotice(`Đã dọn ${res.cleaned} mục nhàn rỗi.`);
      await onMetadataUpdated();
    } catch (err) {
      setError(formatApiError(err, "Không thể dọn dự án nhàn rỗi."));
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
      setNotice(`Đã quét ${next.editors.length} editor cài trên máy.`);
    } catch (err) {
      setError(formatApiError(err, "Không thể quét danh sách editor."));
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
      setError(formatApiError(err, "Không thể lưu editor mặc định."));
    } finally {
      setBusy(false);
    }
  };

  const handleOpenEditor = async (proj: Project) => {
    setError(null);
    try {
      await openInEditor({ targetType: "project", workspacePath: proj.path });
    } catch (err) {
      setError(formatApiError(err, "Không thể mở editor."));
    }
  };

  const handleOpenFinder = async (proj: Project) => {
    setError(null);
    try {
      await openProjectFolder({ workspacePath: proj.path });
    } catch (err) {
      setError(formatApiError(err, "Không thể mở thư mục."));
    }
  };

  return (
    <div
      className="sheet-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Quản lý dự án và editor"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="sheet-panel projects-sheet-panel">
        <div className="sheet-header">
          <h2 className="sheet-title">Quản lý dự án</h2>
          <button
            type="button"
            className="icon-btn"
            aria-label="Đóng"
            onClick={onClose}
          >
            ×
          </button>
        </div>

        <div className="segmented projects-tabs" role="tablist">
          {(
            [
              ["import", "Import"],
              ["create", "Tạo mới"],
              ["clone", "Clone Git"],
              ["manage", "Quản lý"],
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
                  ↑ Lên
                </button>
                <span className="projects-path-text" title={listing?.path}>
                  {listing?.path || "Đang tải..."}
                </span>
                <button
                  type="button"
                  className="btn btn--sm"
                  disabled={busy || browsing || !listing?.parent || !listing?.path}
                  onClick={() => {
                    if (listing?.path) void handleImport(listing.path);
                  }}
                >
                  Import thư mục này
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
                  <p className="muted-text">Đang duyệt thư mục...</p>
                ) : (listing?.entries.length ?? 0) === 0 ? (
                  <p className="muted-text">Không có thư mục con nào.</p>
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
                        {entry.imported ? "Đã thêm" : "Import"}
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
                Tên dự án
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
                Thư mục cha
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
                <span>Khởi tạo Git repository (`git init`)</span>
              </label>
              <button
                type="button"
                className="btn btn--primary"
                disabled={busy || !createName.trim()}
                onClick={() => void handleCreate()}
              >
                {busy ? "Đang tạo..." : "Tạo dự án"}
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
                Thư mục cha
              </label>
              <input
                id="pm-clone-parent"
                type="text"
                className="text-input"
                value={cloneParentDir}
                onChange={(e) => setCloneParentDir(e.target.value)}
              />
              <label className="field-label" htmlFor="pm-clone-folder">
                Tên thư mục (tùy chọn)
              </label>
              <input
                id="pm-clone-folder"
                type="text"
                className="text-input"
                placeholder="Tự suy từ tên repo"
                value={cloneFolderName}
                onChange={(e) => setCloneFolderName(e.target.value)}
              />
              {gitAccounts.length > 0 && (
                <>
                  <label className="field-label" htmlFor="pm-clone-account">
                    Tài khoản Git đã lưu (tự dùng PAT trên máy chủ)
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
                    <option value="">Không chọn (repo công khai hoặc nhập PAT bên dưới)</option>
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
                  ? "Hoặc ghi đè bằng PAT dùng 1 lần (tùy chọn)"
                  : "Access Token / PAT dùng 1 lần (không lưu đĩa)"}
              </label>
              <input
                id="pm-clone-token"
                type="password"
                autoComplete="off"
                className="text-input"
                placeholder="ghp_... hoặc glpat-..."
                value={cloneToken}
                onChange={(e) => setCloneToken(e.target.value)}
              />
              <button
                type="button"
                className="btn btn--primary"
                disabled={busy || !cloneUrl.trim()}
                onClick={() => void handleClone()}
              >
                {busy ? "Đang gửi..." : "Bắt đầu Clone"}
              </button>

              {cloneJobs.length > 0 && (
                <div className="projects-clone-jobs">
                  <div className="field-label">Trạng thái clone</div>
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
                          ? "Đang clone..."
                          : job.status === "done"
                            ? "Hoàn tất"
                            : "Lỗi"}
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
                  Thư mục workspace mặc định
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
                    Lưu
                  </button>
                </div>
              </div>

              {editors?.localSupported && (
                <div className="projects-manage-block">
                  <label className="field-label" htmlFor="pm-default-editor">
                    Editor mặc định (chỉ máy host)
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
                        <option value="">Không tìm thấy editor</option>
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
                      ↻ Quét
                    </button>
                  </div>
                </div>
              )}

              <div className="projects-manage-header">
                <span className="field-label">
                  Dự án ({projects.length})
                </span>
                <button
                  type="button"
                  className="btn btn--sm"
                  disabled={busy}
                  onClick={() => void handleCleanIdle()}
                >
                  Dọn dự án nhàn rỗi
                </button>
              </div>

              <div className="projects-list">
                {projects.length === 0 ? (
                  <p className="muted-text">Chưa có dự án nào.</p>
                ) : (
                  projects.map((proj) => {
                    const isRegistered =
                      !proj.id.startsWith("inferred:") && proj.id.length > 0;
                    return (
                      <div key={proj.id || proj.name} className="projects-item-row">
                        <div className="projects-item-meta">
                          <strong>{proj.name}</strong>
                          <span className="muted-text" title={proj.path}>
                            {proj.path || "Chưa có đường dẫn"}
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
                              Gỡ
                            </button>
                          )}
                          <button
                            type="button"
                            className="btn btn--sm"
                            disabled={busy}
                            onClick={() => void handleHide(proj)}
                          >
                            Ẩn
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
                    Dự án đã ẩn ({hiddenProjects.length})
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
                          Hiện lại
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
