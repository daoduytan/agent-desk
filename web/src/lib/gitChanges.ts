import type {
  AmendOutcome,
  CommitOutcome,
  DiffFileGroup,
  DiffFileStatus,
  DiffFileSummary,
  FetchOutcome,
  GitRepoStatus,
  PullOutcome,
  PushOutcome,
} from "../types.ts";

/** Canonical working-tree groups shown in the Changes sub-tab. */
export type GitFileGroup = DiffFileGroup;

export interface GroupedGitFiles {
  staged: DiffFileSummary[];
  unstaged: DiffFileSummary[];
  untracked: DiffFileSummary[];
}

export const UNBORN_HEAD_AMEND_ERROR =
  "Cannot amend before the initial commit (HEAD is unborn).";

export const PROTECTED_BRANCH_WARNING =
  "You are on a protected branch. Confirm before committing or pushing.";

export const AMEND_PUSHED_WARNING =
  "This commit is already pushed to upstream. Amending rewrites history and will require a force-push to update the remote.";

export interface CommitFormState {
  message: string;
  amend: boolean;
  branch: string | null;
  hasHead: boolean;
  headOid: string | null;
  upstream: string | null;
  aheadCount: number;
  behindCount: number;
  isProtectedBranch: boolean;
  headIsPushed: boolean;
  protectedBranchAcknowledged: boolean;
  amendPushedAcknowledged: boolean;
  committing: boolean;
  pushing: boolean;
  pulling: boolean;
  fetching: boolean;
  error: string | null;
  statusMessage: string | null;
}

function trimToNull(value?: string | null): string | null {
  const clean = (value ?? "").trim();
  return clean.length > 0 ? clean : null;
}

export function isProtectedBranchName(branch?: string | null): boolean {
  const clean = (branch ?? "").trim();
  return clean === "main" || clean === "master";
}

export function resolveFileGroup(file: DiffFileSummary): GitFileGroup {
  if (
    file.group === "staged" ||
    file.group === "unstaged" ||
    file.group === "untracked"
  ) {
    return file.group;
  }
  return file.status === "untracked" ? "untracked" : "unstaged";
}

/** Splits working-tree files into staged, unstaged, and untracked buckets. */
export function groupGitFiles(
  files: readonly DiffFileSummary[]
): GroupedGitFiles {
  const grouped: GroupedGitFiles = {
    staged: [],
    unstaged: [],
    untracked: [],
  };
  for (const file of files) {
    grouped[resolveFileGroup(file)].push(file);
  }
  return grouped;
}

export function gitFileGroupLabel(group: GitFileGroup): string {
  switch (group) {
    case "staged":
      return "Staged";
    case "unstaged":
      return "Unstaged";
    case "untracked":
      return "Untracked";
  }
}

export function changeStatusBadge(status: DiffFileStatus): string {
  switch (status) {
    case "modified":
      return "M";
    case "added":
      return "A";
    case "deleted":
      return "D";
    case "renamed":
      return "R";
    case "untracked":
      return "?";
  }
}

export function canStageFiles(group: GitFileGroup): boolean {
  return group === "unstaged" || group === "untracked";
}

export function canUnstageFile(group: GitFileGroup): boolean {
  return group === "staged";
}

export function canDiscardFile(group: GitFileGroup): boolean {
  return group === "unstaged" || group === "untracked";
}

export function canStageHunk(group: GitFileGroup): boolean {
  return group === "unstaged";
}

export function canUnstageHunk(group: GitFileGroup): boolean {
  return group === "staged";
}

export function canDiscardHunk(group: GitFileGroup): boolean {
  return group === "unstaged";
}

export function discardFilePrompt(group: GitFileGroup, path: string): string {
  return group === "untracked"
    ? `Delete untracked file ${path}?`
    : `Discard changes in ${path}?`;
}

export function discardHunkPrompt(path: string, hunkIndex: number): string {
  const oneBased = Math.max(1, Math.trunc(hunkIndex) + 1);
  return `Discard hunk #${oneBased} in ${path}?`;
}

export function protectedBranchWarningMessage(
  branch?: string | null
): string {
  const clean = trimToNull(branch);
  return clean
    ? `You are committing directly to protected branch \`${clean}\`. Confirm to proceed.`
    : PROTECTED_BRANCH_WARNING;
}

export function amendPushedWarningMessage(): string {
  return AMEND_PUSHED_WARNING;
}

export function createCommitFormState(
  status?: GitRepoStatus | null
): CommitFormState {
  const base: CommitFormState = {
    message: "",
    amend: false,
    branch: null,
    hasHead: false,
    headOid: null,
    upstream: null,
    aheadCount: 0,
    behindCount: 0,
    isProtectedBranch: false,
    headIsPushed: false,
    protectedBranchAcknowledged: false,
    amendPushedAcknowledged: false,
    committing: false,
    pushing: false,
    pulling: false,
    fetching: false,
    error: null,
    statusMessage: null,
  };
  return status ? syncCommitFormWithStatus(base, status) : base;
}

/**
 * Synchronizes branch, HEAD, upstream, and safety flags from a repo status snapshot.
 * Mirrors `CommitFormState::sync_from_repo_status` on the desktop side.
 */
export function syncCommitFormWithStatus(
  form: CommitFormState,
  status: GitRepoStatus
): CommitFormState {
  const nextBranch = trimToNull(status.branch);
  const nextHeadOid = trimToNull(status.headOid);
  const hasHead = nextHeadOid !== null;
  const nextUpstream = trimToNull(status.upstream);
  const protectedAck =
    form.branch === nextBranch ? form.protectedBranchAcknowledged : false;
  let amendPushedAck =
    form.headOid === nextHeadOid ? form.amendPushedAcknowledged : false;
  let amend = form.amend;
  if (!hasHead && amend) {
    amend = false;
    amendPushedAck = false;
  }
  const isProtected =
    status.isProtectedBranch ||
    (nextBranch !== null && isProtectedBranchName(nextBranch));
  return {
    ...form,
    branch: nextBranch,
    hasHead,
    headOid: nextHeadOid,
    upstream: nextUpstream,
    aheadCount: Math.max(0, Math.trunc(status.aheadBehind?.ahead ?? 0)),
    behindCount: Math.max(0, Math.trunc(status.aheadBehind?.behind ?? 0)),
    isProtectedBranch: isProtected,
    headIsPushed:
      hasHead && nextUpstream !== null && status.aheadBehind?.ahead === 0,
    protectedBranchAcknowledged: protectedAck,
    amendPushedAcknowledged: amendPushedAck,
    amend,
  };
}

export function setCommitFormMessage(
  form: CommitFormState,
  message: string
): CommitFormState {
  return { ...form, message, error: null };
}

export function setCommitFormAmend(
  form: CommitFormState,
  amend: boolean
): CommitFormState {
  if (amend && !form.hasHead) {
    return {
      ...form,
      amend: false,
      amendPushedAcknowledged: false,
      error: UNBORN_HEAD_AMEND_ERROR,
    };
  }
  if (form.amend !== amend) {
    return {
      ...form,
      amend,
      amendPushedAcknowledged: false,
      error: null,
    };
  }
  return { ...form, error: null };
}

export function acknowledgeProtectedBranch(
  form: CommitFormState,
  acknowledged: boolean
): CommitFormState {
  return { ...form, protectedBranchAcknowledged: acknowledged };
}

export function acknowledgeAmendPushed(
  form: CommitFormState,
  acknowledged: boolean
): CommitFormState {
  return { ...form, amendPushedAcknowledged: acknowledged };
}

export function isUnbornHead(
  input?:
    | Pick<CommitFormState, "hasHead">
    | Pick<GitRepoStatus, "headOid">
    | null
): boolean {
  if (!input) return true;
  if ("hasHead" in input) return !input.hasHead;
  return trimToNull(input.headOid) === null;
}

export function isHeadAlreadyPushed(form: CommitFormState): boolean {
  return form.headIsPushed;
}

export function needsProtectedBranchWarning(form: CommitFormState): boolean {
  return form.isProtectedBranch;
}

export function needsProtectedBranchConfirmation(
  form: CommitFormState
): boolean {
  return form.isProtectedBranch && !form.protectedBranchAcknowledged;
}

export function needsAmendPushedWarning(form: CommitFormState): boolean {
  return form.amend && form.headIsPushed;
}

export function needsAmendPushedConfirmation(
  form: CommitFormState
): boolean {
  return form.amend && form.headIsPushed && !form.amendPushedAcknowledged;
}

export function canSubmitCommit(
  form: CommitFormState,
  stagedCount: number
): boolean {
  if (form.committing || form.pushing || form.pulling || form.fetching) {
    return false;
  }
  if (form.message.trim().length === 0) return false;
  return form.amend ? form.hasHead : stagedCount > 0;
}

export function canSubmitCommitConfirmed(
  form: CommitFormState,
  stagedCount: number
): boolean {
  return (
    canSubmitCommit(form, stagedCount) &&
    !needsProtectedBranchConfirmation(form) &&
    !needsAmendPushedConfirmation(form)
  );
}

export function clearCommitFormDraft(form: CommitFormState): CommitFormState {
  return {
    ...form,
    message: "",
    amend: false,
    protectedBranchAcknowledged: false,
    amendPushedAcknowledged: false,
    committing: false,
    pushing: false,
    pulling: false,
    fetching: false,
    error: null,
  };
}

export function formatCommitOutcome(outcome: CommitOutcome): string {
  const message = outcome.message?.trim();
  if (message) return message;
  const branch = trimToNull(outcome.branch);
  return `Committed ${outcome.shortHash}${branch ? ` on ${branch}` : ""}.`;
}

export function formatAmendOutcome(outcome: AmendOutcome): string {
  const branch = trimToNull(outcome.branch);
  const shortHash = outcome.shortHash || outcome.commitHash.slice(0, 7);
  if (outcome.wasPushed || outcome.previousHeadPushed) {
    return `Amended ${shortHash}${
      branch ? ` on ${branch}` : ""
    }. The previous commit was already pushed; update the remote with a force-push if needed.`;
  }
  return `Amended ${shortHash}${branch ? ` on ${branch}` : ""}.`;
}

export function formatFetchOutcome(outcome: FetchOutcome): string {
  const branch = trimToNull(outcome.branch);
  const suffix = branch ? ` for ${branch}` : "";
  if (outcome.updated) {
    return `Fetched and pruned remote refs (updates available)${suffix}.`;
  }
  return `Fetched and pruned remote refs (already up to date)${suffix}.`;
}

export function formatPullOutcome(outcome: PullOutcome): string {
  const branch = outcome.branch || "current branch";
  if (!outcome.updated) {
    return `Already up to date on ${branch}.`;
  }
  return `Pulled ${outcome.upstream} into ${branch} (fast-forward only).`;
}

export function formatPushOutcome(outcome: PushOutcome): string {
  return `Pushed ${outcome.branch} to ${outcome.remote}.`;
}
