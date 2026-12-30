import { useEffect, useMemo, useState } from "react";
import {
  GIT_PANEL_TABS,
  gitPanelTabLabel,
  type GitPanelTab,
} from "../lib/gitPanel";
import type {
  GitAccountPublic,
  Project,
  WatchedRepo,
} from "../types";
import { GitChangesView } from "./GitChangesView";
import { PullRequestsView } from "./PullRequestsView";

const GIT_PROJECT_STORAGE_KEY = "agent-desk.git.selectedProjectId";

function readStoredProjectId(): string {
  try {
    return window.localStorage.getItem(GIT_PROJECT_STORAGE_KEY) ?? "";
  } catch {
    return "";
  }
}

function storeProjectId(projectId: string): void {
  try {
    if (projectId) {
      window.localStorage.setItem(GIT_PROJECT_STORAGE_KEY, projectId);
    } else {
      window.localStorage.removeItem(GIT_PROJECT_STORAGE_KEY);
    }
  } catch {
    // Ignore storage failures (private mode, quota, etc.).
  }
}

interface GitViewProps {
  projects: Project[];
  tab: GitPanelTab;
  selectedPrRepoId: string | null;
  selectedPrNumber: number | null;
  accounts: GitAccountPublic[];
  watchedRepos: WatchedRepo[];
  prRefreshSignal: number;
  onChangeTab: (tab: GitPanelTab) => void;
  onSelectPr: (repoId: string, number: number) => void;
  onBackToList: () => void;
  onBackToInbox: () => void;
  onOpenGitSettings: () => void;
  onStateChanged: () => Promise<void>;
}

const TAB_DESCRIPTIONS: Record<Exclude<GitPanelTab, "changes" | "prs">, string> = {
  graph:
    "Browse commit history and inspect commit diffs. The mobile Graph tab is not available yet.",
  branches:
    "Manage local and remote branches, switches, renames, and deletions. The mobile Branches tab is not available yet.",
  stash:
    "Save, pop, and drop stashes. The mobile Stash tab is not available yet.",
};

function GitTabPlaceholder({
  tab,
}: {
  tab: Exclude<GitPanelTab, "changes" | "prs">;
}) {
  return (
    <div className="git-tab-placeholder">
      <div className="empty-state">
        <p className="empty-state-title">{gitPanelTabLabel(tab)}</p>
        <p className="empty-state-desc">{TAB_DESCRIPTIONS[tab]}</p>
      </div>
    </div>
  );
}

export function GitView({
  projects,
  tab,
  selectedPrRepoId,
  selectedPrNumber,
  accounts,
  watchedRepos,
  prRefreshSignal,
  onChangeTab,
  onSelectPr,
  onBackToList,
  onBackToInbox,
  onOpenGitSettings,
  onStateChanged,
}: GitViewProps) {
  const [selectedProjectId, setSelectedProjectId] = useState<string>(() =>
    readStoredProjectId()
  );
  const [refreshSignal, setRefreshSignal] = useState(0);

  const selectedProject = useMemo(
    () => projects.find((project) => project.id === selectedProjectId) ?? null,
    [projects, selectedProjectId]
  );

  useEffect(() => {
    if (projects.length === 0) {
      if (selectedProjectId) {
        setSelectedProjectId("");
        storeProjectId("");
      }
      return;
    }
    if (projects.some((project) => project.id === selectedProjectId)) {
      return;
    }
    const stored = readStoredProjectId();
    const next =
      projects.find((project) => project.id === stored) ?? projects[0];
    setSelectedProjectId(next.id);
    storeProjectId(next.id);
  }, [projects, selectedProjectId]);

  const handleSelectProject = (projectId: string) => {
    setSelectedProjectId(projectId);
    storeProjectId(projectId);
  };

  return (
    <div className="git-screen">
      <header className="git-top-bar">
        <button type="button" className="ghost-btn" onClick={onBackToInbox}>
          ← Sessions
        </button>
        <div className="git-top-bar-title">Git</div>
        <div className="git-top-bar-actions">
          <button
            type="button"
            className="ghost-btn small"
            onClick={() => setRefreshSignal((value) => value + 1)}
          >
            Refresh
          </button>
        </div>
      </header>

      <div className="git-shell">
        <div className="git-project-row">
          <label className="git-project-label" htmlFor="git-project-select">
            Project
          </label>
          <select
            id="git-project-select"
            className="select-input git-project-select"
            value={selectedProjectId}
            disabled={projects.length === 0}
            onChange={(event) => handleSelectProject(event.target.value)}
          >
            {projects.length === 0 ? (
              <option value="">No projects available</option>
            ) : (
              projects.map((project) => (
                <option key={project.id} value={project.id}>
                  {project.name}
                </option>
              ))
            )}
          </select>
        </div>

        <nav
          className="git-subtabs"
          role="tablist"
          aria-label="Git sections"
        >
          {GIT_PANEL_TABS.map((entry) => {
            const active = entry === tab;
            return (
              <button
                key={entry}
                type="button"
                role="tab"
                aria-selected={active}
                data-git-tab={entry}
                className={`git-subtab${active ? " is-active" : ""}`}
                onClick={() => onChangeTab(entry)}
              >
                {gitPanelTabLabel(entry)}
              </button>
            );
          })}
        </nav>

        {selectedProject && (
          <div className="git-project-path" title={selectedProject.path}>
            {selectedProject.path}
          </div>
        )}

        <div className="git-tab-content" role="tabpanel">
          {tab === "changes" && (
            <GitChangesView
              projectId={selectedProject?.id ?? null}
              refreshSignal={refreshSignal}
              onStateChanged={onStateChanged}
            />
          )}
          {tab === "graph" && <GitTabPlaceholder tab="graph" />}
          {tab === "branches" && <GitTabPlaceholder tab="branches" />}
          {tab === "stash" && <GitTabPlaceholder tab="stash" />}
          {tab === "prs" && (
            <PullRequestsView
              embedded
              accounts={accounts}
              watchedRepos={watchedRepos}
              selectedRepoId={selectedPrRepoId}
              selectedNumber={selectedPrNumber}
              refreshSignal={prRefreshSignal + refreshSignal}
              onBackToInbox={onBackToInbox}
              onSelectPr={onSelectPr}
              onBackToList={onBackToList}
              onOpenGitSettings={onOpenGitSettings}
              onStateChanged={onStateChanged}
            />
          )}
        </div>
      </div>
    </div>
  );
}
