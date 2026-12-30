import type { DirtyWorkingTree, GitRepoStatus } from "../types.ts";

/** Sub-tabs inside the unified Git panel. */
export type GitPanelTab = "changes" | "graph" | "branches" | "stash" | "prs";

/** Alias matching the desktop `GitSubTab` naming. */
export type GitSubTab = GitPanelTab;

export const GIT_PANEL_TABS: readonly GitPanelTab[] = [
  "changes",
  "graph",
  "branches",
  "stash",
  "prs",
];

export const GIT_PANEL_TAB_LABELS: Record<GitPanelTab, string> = {
  changes: "Changes",
  graph: "Graph",
  branches: "Branches",
  stash: "Stash",
  prs: "Pull Requests",
};

export interface ParsedGitRoute {
  open: boolean;
  tab: GitPanelTab;
}

export function gitPanelTabLabel(tab: GitPanelTab): string {
  return GIT_PANEL_TAB_LABELS[tab] ?? GIT_PANEL_TAB_LABELS.changes;
}

export function normalizeGitPanelTab(raw?: string | null): GitPanelTab {
  const clean = (raw ?? "").trim().toLowerCase();
  switch (clean) {
    case "changes":
      return "changes";
    case "graph":
      return "graph";
    case "branches":
      return "branches";
    case "stash":
      return "stash";
    case "prs":
    case "pulls":
    case "pull-requests":
    case "pullrequests":
      return "prs";
    default:
      return "changes";
  }
}

/**
 * Parses `#/git`, `#/git/<subtab>` (and query strings) into a Git panel route.
 *
 * Legacy `#/prs` links (including `#/prs/<repo>/<number>`) stay valid and map
 * to the `prs` sub-tab.
 */
export function parseGitRouteFromHash(hash: string): ParsedGitRoute {
  const trimmed = hash.trim();
  if (!trimmed.startsWith("#") && !trimmed.startsWith("/#")) {
    return { open: false, tab: "changes" };
  }
  const cleaned = trimmed.replace(/^\/?#/, "");
  const withoutQuery = cleaned.split("?")[0] ?? "";
  const parts = withoutQuery.split("/").filter(Boolean);
  if (parts.length === 0) {
    return { open: false, tab: "changes" };
  }
  const head = parts[0].toLowerCase();
  if (head === "prs") {
    return { open: true, tab: "prs" };
  }
  if (head !== "git") {
    return { open: false, tab: "changes" };
  }
  return {
    open: true,
    tab: normalizeGitPanelTab(parts[1]),
  };
}

export function hashForGit(tab: GitPanelTab = "changes"): string {
  return `#/git/${normalizeGitPanelTab(tab)}`;
}

export function formatShortSha(sha: string, length = 7): string {
  const clean = sha.trim();
  const limit = Math.max(1, Math.trunc(length));
  return clean.length > limit ? clean.slice(0, limit) : clean;
}

/** Formats ahead/behind counts as `↑n ↓m` when either count is non-zero. */
export function formatAheadBehindBadge(
  ahead: number,
  behind: number
): string | null {
  const a = Math.max(0, Math.trunc(ahead) || 0);
  const b = Math.max(0, Math.trunc(behind) || 0);
  if (a === 0 && b === 0) return null;
  return `↑${a} ↓${b}`;
}

type WorkingTreeCounts = Pick<
  GitRepoStatus,
  "stagedCount" | "unstagedCount" | "untrackedCount" | "conflictedCount"
>;

function dirtyTreeParts(counts: WorkingTreeCounts): string[] {
  const parts: string[] = [];
  if (counts.stagedCount > 0) parts.push(`${counts.stagedCount} staged`);
  if (counts.unstagedCount > 0) parts.push(`${counts.unstagedCount} unstaged`);
  if (counts.untrackedCount > 0) {
    parts.push(`${counts.untrackedCount} untracked`);
  }
  if (counts.conflictedCount > 0) {
    parts.push(`${counts.conflictedCount} conflicted`);
  }
  return parts;
}

export function formatDirtyTreeCounts(dirty: DirtyWorkingTree): string {
  const parts = dirtyTreeParts(dirty);
  return parts.length > 0 ? parts.join(", ") : "uncommitted changes";
}

/** Formats the warning shown when a dirty working tree blocks a branch switch. */
export function formatDirtyTreeSummary(dirty: DirtyWorkingTree): string {
  const summary = formatDirtyTreeCounts(dirty);
  return `Cannot switch to \`${dirty.targetBranch}\` with dirty working tree (${summary}). Stash changes and switch?`;
}

/**
 * Formats a Git timestamp (Unix seconds, as returned by commit/stash APIs) as a
 * compact relative label. Millisecond values are tolerated for callers that
 * already converted them.
 */
export function formatGitRelativeTime(
  timestampSeconds?: number | null,
  nowMs: number = Date.now()
): string {
  if (!timestampSeconds || timestampSeconds <= 0) return "";
  const ms =
    timestampSeconds > 1e12 ? timestampSeconds : timestampSeconds * 1000;
  const diffSec = Math.max(0, Math.floor((nowMs - ms) / 1000));
  if (diffSec < 60) return "just now";
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m ago`;
  if (diffSec < 86400) return `${Math.floor(diffSec / 3600)}h ago`;
  if (diffSec < 86400 * 30) return `${Math.floor(diffSec / 86400)}d ago`;
  return new Date(ms).toLocaleDateString("vi-VN");
}

export function formatGitStatusSummary(
  status: Pick<
    GitRepoStatus,
    "stagedCount" | "unstagedCount" | "untrackedCount" | "conflictedCount"
  >
): string {
  const parts = dirtyTreeParts(status);
  return parts.length > 0 ? parts.join(", ") : "Clean";
}
