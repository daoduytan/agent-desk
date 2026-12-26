import { useEffect } from "react";
import type { WsConnectionStatus } from "../types";
import {
  CloseIcon,
  FolderIcon,
  GitPullRequestIcon,
  LayersIcon,
  MessageSquareIcon,
  PlusIcon,
  PuzzleIcon,
  RefreshIcon,
  SettingsIcon,
  WorkflowIcon,
} from "./MobileIcons";

export interface DrawerProjectItem {
  name: string;
  sessionCount: number;
  hasWaitingPermission: boolean;
  hasRunning: boolean;
}

interface MobileNavDrawerProps {
  open: boolean;
  appName: string;
  wsStatus: WsConnectionStatus;
  wsStatusLabel: string;
  loading: boolean;
  totalSessions: number;
  selectedProject: string;
  projectItems: DrawerProjectItem[];
  activeFeatureCount: number;
  waitingFeatureConfirmCount: number;
  activeWorkflowCount: number;
  waitingCheckpointCount: number;
  openPrCount: number;
  activeCloneCount: number;
  extensionsCount: number;
  onClose: () => void;
  onSelectAllSessions: () => void;
  onSelectProject: (projectName: string) => void;
  onOpenNewSession: () => void;
  onOpenFeatures?: () => void;
  onOpenWorkflows: () => void;
  onOpenPullRequests: () => void;
  onOpenProjects: () => void;
  onOpenExtensions: () => void;
  onOpenSettings: () => void;
  onRefresh: () => void;
}

export function MobileNavDrawer({
  open,
  appName,
  wsStatus,
  wsStatusLabel,
  loading,
  totalSessions,
  selectedProject,
  projectItems,
  activeFeatureCount,
  waitingFeatureConfirmCount,
  activeWorkflowCount,
  waitingCheckpointCount,
  openPrCount,
  activeCloneCount,
  extensionsCount,
  onClose,
  onSelectAllSessions,
  onSelectProject,
  onOpenNewSession,
  onOpenFeatures,
  onOpenWorkflows,
  onOpenPullRequests,
  onOpenProjects,
  onOpenExtensions,
  onOpenSettings,
  onRefresh,
}: MobileNavDrawerProps) {
  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    document.addEventListener("keydown", onKeyDown);
    document.body.classList.add("mobile-drawer-open");
    return () => {
      document.removeEventListener("keydown", onKeyDown);
      document.body.classList.remove("mobile-drawer-open");
    };
  }, [open, onClose]);

  const handleAction = (fn?: () => void) => {
    onClose();
    fn?.();
  };

  return (
    <>
      {open && (
        <div
          className="mobile-drawer-backdrop"
          aria-hidden="true"
          onClick={onClose}
        />
      )}
      <aside
        id="mobile-nav-drawer"
        className={`mobile-nav-drawer${open ? " is-open" : ""}`}
        aria-label="Menu điều hướng"
        aria-hidden={!open}
      >
        <div className="mobile-drawer-head">
          <button
            type="button"
            className="mobile-drawer-brand"
            onClick={() => handleAction(onSelectAllSessions)}
          >
            <img className="brand-icon" src="/favicon.svg" alt={appName} />
            <span className="mobile-drawer-brand-name">{appName}</span>
          </button>

          <div className="mobile-drawer-head-actions">
            <button
              type="button"
              className="drawer-icon-btn"
              aria-label="Cài đặt"
              title="Cài đặt"
              onClick={() => handleAction(onOpenSettings)}
            >
              <SettingsIcon size={17} />
            </button>
            <button
              type="button"
              className="drawer-icon-btn"
              aria-label="Đóng menu"
              title="Đóng menu"
              onClick={onClose}
            >
              <CloseIcon size={18} />
            </button>
          </div>
        </div>

        <div className="mobile-drawer-cta">
          <button
            type="button"
            className="btn btn--primary mobile-drawer-new-btn"
            onClick={() => handleAction(onOpenNewSession)}
          >
            <PlusIcon size={17} />
            <span>Tạo phiên mới</span>
          </button>
        </div>

        <div className="mobile-drawer-scroll">
          <nav className="mobile-drawer-nav" aria-label="Điều hướng chính">
            <button
              type="button"
              className={`drawer-nav-row${
                selectedProject === "all" ? " is-active" : ""
              }`}
              onClick={() => handleAction(onSelectAllSessions)}
            >
              <span className="drawer-nav-main">
                <MessageSquareIcon size={17} />
                <span>Tất cả phiên</span>
              </span>
              <span className="drawer-nav-count tabular">{totalSessions}</span>
            </button>

            {onOpenFeatures && (
              <button
                type="button"
                className={`drawer-nav-row${
                  waitingFeatureConfirmCount > 0 ? " is-warn" : ""
                }`}
                onClick={() => handleAction(onOpenFeatures)}
              >
                <span className="drawer-nav-main">
                  <LayersIcon size={17} />
                  <span>Features</span>
                </span>
                {waitingFeatureConfirmCount > 0 ? (
                  <span className="drawer-nav-badge drawer-nav-badge--warn">
                    {waitingFeatureConfirmCount}
                  </span>
                ) : activeFeatureCount > 0 ? (
                  <span className="drawer-nav-badge">{activeFeatureCount}</span>
                ) : null}
              </button>
            )}

            <button
              type="button"
              className={`drawer-nav-row${
                waitingCheckpointCount > 0 ? " is-warn" : ""
              }`}
              onClick={() => handleAction(onOpenWorkflows)}
            >
              <span className="drawer-nav-main">
                <WorkflowIcon size={17} />
                <span>Workflows</span>
              </span>
              {waitingCheckpointCount > 0 ? (
                <span className="drawer-nav-badge drawer-nav-badge--warn">
                  {waitingCheckpointCount}
                </span>
              ) : activeWorkflowCount > 0 ? (
                <span className="drawer-nav-badge">{activeWorkflowCount}</span>
              ) : null}
            </button>

            <button
              type="button"
              className="drawer-nav-row"
              onClick={() => handleAction(onOpenPullRequests)}
            >
              <span className="drawer-nav-main">
                <GitPullRequestIcon size={17} />
                <span>PR / MR</span>
              </span>
              {openPrCount > 0 && (
                <span className="drawer-nav-badge">{openPrCount}</span>
              )}
            </button>

            <button
              type="button"
              className="drawer-nav-row"
              onClick={() => handleAction(onOpenProjects)}
            >
              <span className="drawer-nav-main">
                <FolderIcon size={17} />
                <span>Quản lý dự án</span>
              </span>
              {activeCloneCount > 0 && (
                <span className="drawer-nav-badge">{activeCloneCount}</span>
              )}
            </button>

            <button
              type="button"
              className="drawer-nav-row"
              onClick={() => handleAction(onOpenExtensions)}
            >
              <span className="drawer-nav-main">
                <PuzzleIcon size={17} />
                <span>Extensions</span>
              </span>
              {extensionsCount > 0 && (
                <span className="drawer-nav-count tabular">
                  {extensionsCount}
                </span>
              )}
            </button>
          </nav>

          {projectItems.length > 0 && (
            <section className="mobile-drawer-section" aria-label="Dự án">
              <div className="mobile-drawer-section-head">
                <span>Dự án</span>
                <button
                  type="button"
                  className="mobile-drawer-section-action"
                  onClick={() => handleAction(onOpenProjects)}
                >
                  Quản lý
                </button>
              </div>
              <div className="mobile-drawer-projects">
                {projectItems.map((proj) => {
                  const isActive = selectedProject === proj.name;
                  return (
                    <button
                      key={proj.name}
                      type="button"
                      className={`drawer-nav-row drawer-project-row${
                        isActive ? " is-active" : ""
                      }`}
                      onClick={() =>
                        handleAction(() => onSelectProject(proj.name))
                      }
                    >
                      <span className="drawer-nav-main">
                        <span
                          className={`drawer-project-dot${
                            proj.hasWaitingPermission
                              ? " is-warn"
                              : proj.hasRunning
                                ? " is-run"
                                : ""
                          }`}
                          aria-hidden="true"
                        />
                        <span className="drawer-project-name">{proj.name}</span>
                      </span>
                      <span className="drawer-nav-count tabular">
                        {proj.sessionCount}
                      </span>
                    </button>
                  );
                })}
              </div>
            </section>
          )}
        </div>

        <footer className="mobile-drawer-footer">
          <div className="mobile-drawer-status">
            <span className={`ws-dot ws-dot--${wsStatus}`} />
            <span>{wsStatusLabel}</span>
          </div>
          <button
            type="button"
            className="drawer-refresh-btn"
            aria-label="Làm mới danh sách"
            title="Làm mới"
            disabled={loading}
            onClick={() => {
              onRefresh();
            }}
          >
            <RefreshIcon
              size={15}
              className={loading ? "spin-icon" : undefined}
            />
            <span>Làm mới</span>
          </button>
        </footer>
      </aside>
    </>
  );
}
