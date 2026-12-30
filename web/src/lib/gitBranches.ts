import type { BranchInfo } from "../types.ts";

export interface GroupedGitBranches {
  local: BranchInfo[];
  remote: BranchInfo[];
}

export interface DeleteBranchGuard {
  allowed: boolean;
  reason: string | null;
}

export function groupGitBranches(
  branches: readonly BranchInfo[]
): GroupedGitBranches {
  const local: BranchInfo[] = [];
  const remote: BranchInfo[] = [];
  for (const branch of branches) {
    if (branch.isRemote) remote.push(branch);
    else local.push(branch);
  }
  return { local, remote };
}

export function filterGitBranches(
  branches: readonly BranchInfo[],
  query: string
): BranchInfo[] {
  const needle = query.trim().toLowerCase();
  if (!needle) return [...branches];
  return branches.filter((branch) =>
    branch.name.toLowerCase().includes(needle)
  );
}

export function validateBranchNameInput(name: string): string | null {
  const value = name.trim();
  if (!value) return "Branch name is required.";
  if (value === "HEAD" || value === "@") {
    return "Branch name cannot be HEAD or @.";
  }
  if (value.startsWith("-")) {
    return 'Branch name cannot start with "-".';
  }
  if (/\s/.test(value) || /[\u0000-\u001f\u007f]/.test(value)) {
    return "Branch name cannot contain whitespace or control characters.";
  }
  if (
    value.includes("..") ||
    value.includes("@{") ||
    /[~^:?*[\\]/.test(value) ||
    value.startsWith("/") ||
    value.endsWith("/") ||
    value.includes("//") ||
    value.endsWith(".") ||
    value.split("/").some((part) => part.startsWith(".") || part.endsWith(".lock"))
  ) {
    return "Invalid branch name.";
  }
  return null;
}

export function validateBranchRename(
  oldName: string,
  newName: string
): string | null {
  const current = oldName.trim();
  if (!current) return "Original branch name is required.";
  const next = newName.trim();
  const validation = validateBranchNameInput(next);
  if (validation) return validation;
  if (next === current) {
    return "New branch name must be different from the current name.";
  }
  return null;
}

export function canDeleteGitBranch(branch: {
  name: string;
  isCurrent: boolean;
  isRemote: boolean;
}): DeleteBranchGuard {
  if (branch.isCurrent) {
    return {
      allowed: false,
      reason: "Cannot delete the currently checked-out branch.",
    };
  }
  if (branch.isRemote) {
    return {
      allowed: false,
      reason: "Cannot delete a remote-tracking branch.",
    };
  }
  if (!branch.name.trim()) {
    return {
      allowed: false,
      reason: "Branch name is required.",
    };
  }
  return { allowed: true, reason: null };
}

export function deleteBranchForceFlag(
  force: boolean,
  forceConfirmed: boolean
): "-d" | "-D" {
  return force && forceConfirmed ? "-D" : "-d";
}

export function canConfirmForceDelete(
  force: boolean,
  forceConfirmed: boolean,
  submitting: boolean
): boolean {
  return force && forceConfirmed && !submitting;
}

export function isUnmergedDeleteError(message: string): boolean {
  return /not (?:fully )?merged/i.test(message);
}

export function buildStashAndSwitchMessage(branch: string): string {
  return `auto-stash before switching to ${branch}`;
}
