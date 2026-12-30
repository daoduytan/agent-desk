import test from "node:test";
import assert from "node:assert/strict";
import {
  getProjectGitChanges,
  getProjectGitFileDiff,
} from "../src/api.ts";
import {
  changeStatusBadge,
  clearCommitFormDraft,
  createCommitFormState,
  discardFilePrompt,
  discardHunkPrompt,
  gitFileGroupLabel,
  groupGitFiles,
  isHeadAlreadyPushed,
  isUnbornHead,
  needsAmendPushedConfirmation,
  needsAmendPushedWarning,
  needsProtectedBranchConfirmation,
  needsProtectedBranchWarning,
  setCommitFormAmend,
  setCommitFormMessage,
  syncCommitFormWithStatus,
  acknowledgeProtectedBranch,
  acknowledgeAmendPushed,
  canSubmitCommit,
  canSubmitCommitConfirmed,
  canDiscardFile,
  canDiscardHunk,
  canStageFiles,
  canStageHunk,
  canUnstageFile,
  canUnstageHunk,
  formatAmendOutcome,
  formatCommitOutcome,
  formatFetchOutcome,
  formatPullOutcome,
  formatPushOutcome,
  UNBORN_HEAD_AMEND_ERROR,
} from "../src/lib/gitChanges.ts";
import type {
  AmendOutcome,
  CommitOutcome,
  DiffFileSummary,
  FetchOutcome,
  GitRepoStatus,
  PullOutcome,
  PushOutcome,
} from "../src/types.ts";

function sampleStatus(overrides: Partial<GitRepoStatus> = {}): GitRepoStatus {
  return {
    repoRoot: "/repo",
    branch: "feature/git",
    detachedHead: false,
    headOid: "deadbeef",
    upstream: "origin/feature/git",
    aheadBehind: { ahead: 0, behind: 0 },
    isDirty: false,
    stagedCount: 0,
    unstagedCount: 0,
    untrackedCount: 0,
    conflictedCount: 0,
    isProtectedBranch: false,
    ...overrides,
  };
}

function file(
  path: string,
  group: DiffFileSummary["group"],
  overrides: Partial<DiffFileSummary> = {}
): DiffFileSummary {
  return {
    path,
    oldPath: "",
    status:
      group === "untracked"
        ? "untracked"
        : group === "staged"
          ? "added"
          : "modified",
    group,
    additions: 1,
    deletions: 0,
    isBinary: false,
    touchedByTask: false,
    ...overrides,
  };
}

test("groupGitFiles splits staged, unstaged, and untracked entries in canonical order", () => {
  const grouped = groupGitFiles([
    file("untracked.txt", "untracked"),
    file("staged.ts", "staged"),
    file("unstaged.ts", "unstaged"),
    file("legacy.ts", undefined, { status: "modified" }),
    file("legacy-new.txt", undefined, { status: "untracked" }),
  ]);
  assert.deepEqual(
    grouped.staged.map((f) => f.path),
    ["staged.ts"]
  );
  assert.deepEqual(
    grouped.unstaged.map((f) => f.path),
    ["unstaged.ts", "legacy.ts"]
  );
  assert.deepEqual(
    grouped.untracked.map((f) => f.path),
    ["untracked.txt", "legacy-new.txt"]
  );
  assert.equal(gitFileGroupLabel("staged"), "Staged");
  assert.equal(gitFileGroupLabel("unstaged"), "Unstaged");
  assert.equal(gitFileGroupLabel("untracked"), "Untracked");
});

test("file and hunk action guards match each working-tree group", () => {
  assert.equal(canStageFiles("unstaged"), true);
  assert.equal(canStageFiles("untracked"), true);
  assert.equal(canStageFiles("staged"), false);
  assert.equal(canUnstageFile("staged"), true);
  assert.equal(canUnstageFile("unstaged"), false);
  assert.equal(canDiscardFile("unstaged"), true);
  assert.equal(canDiscardFile("untracked"), true);
  assert.equal(canDiscardFile("staged"), false);

  assert.equal(canStageHunk("unstaged"), true);
  assert.equal(canStageHunk("staged"), false);
  assert.equal(canStageHunk("untracked"), false);
  assert.equal(canUnstageHunk("staged"), true);
  assert.equal(canUnstageHunk("unstaged"), false);
  assert.equal(canDiscardHunk("unstaged"), true);
  assert.equal(canDiscardHunk("staged"), false);

  assert.equal(
    discardFilePrompt("untracked", "notes/new.md"),
    "Delete untracked file notes/new.md?"
  );
  assert.equal(
    discardFilePrompt("unstaged", "src/app.ts"),
    "Discard changes in src/app.ts?"
  );
  assert.equal(
    discardHunkPrompt("src/app.ts", 0),
    "Discard hunk #1 in src/app.ts?"
  );
  assert.equal(changeStatusBadge("modified"), "M");
  assert.equal(changeStatusBadge("added"), "A");
  assert.equal(changeStatusBadge("deleted"), "D");
  assert.equal(changeStatusBadge("renamed"), "R");
  assert.equal(changeStatusBadge("untracked"), "?");
});

test("commit form tracks protected-branch, unborn HEAD, and amend-pushed guards", () => {
  const unborn = createCommitFormState(
    sampleStatus({
      branch: "main",
      headOid: "",
      upstream: null,
      isProtectedBranch: true,
    })
  );
  assert.equal(isUnbornHead(unborn), true);
  assert.equal(needsProtectedBranchWarning(unborn), true);
  assert.equal(needsProtectedBranchConfirmation(unborn), true);

  const withMessage = setCommitFormMessage(unborn, "initial commit");
  assert.equal(canSubmitCommit(withMessage, 0), false);
  assert.equal(canSubmitCommit(withMessage, 1), true);
  assert.equal(canSubmitCommitConfirmed(withMessage, 1), false);

  const acknowledged = acknowledgeProtectedBranch(withMessage, true);
  assert.equal(canSubmitCommitConfirmed(acknowledged, 1), true);

  const amendAttempt = setCommitFormAmend(acknowledged, true);
  assert.equal(amendAttempt.amend, false);
  assert.equal(amendAttempt.error, UNBORN_HEAD_AMEND_ERROR);
});

test("syncCommitFormWithStatus resets acknowledgements when branch or HEAD changes and warns on pushed amend", () => {
  let form = createCommitFormState(
    sampleStatus({ branch: "main", isProtectedBranch: true })
  );
  form = acknowledgeProtectedBranch(form, true);
  assert.equal(needsProtectedBranchConfirmation(form), false);

  form = syncCommitFormWithStatus(
    form,
    sampleStatus({ branch: "feature/git", headOid: "deadbeef" })
  );
  assert.equal(needsProtectedBranchWarning(form), false);
  assert.equal(form.protectedBranchAcknowledged, false);
  assert.equal(isHeadAlreadyPushed(form), true);

  form = setCommitFormAmend(form, true);
  assert.equal(form.amend, true);
  assert.equal(needsAmendPushedWarning(form), true);
  assert.equal(needsAmendPushedConfirmation(form), true);

  form = setCommitFormMessage(form, "reword commit");
  assert.equal(canSubmitCommit(form, 0), true);
  assert.equal(canSubmitCommitConfirmed(form, 0), false);

  form = acknowledgeAmendPushed(form, true);
  assert.equal(canSubmitCommitConfirmed(form, 0), true);

  // New HEAD / ahead commit clears pushed warning.
  form = syncCommitFormWithStatus(
    form,
    sampleStatus({
      branch: "feature/git",
      headOid: "cafebabe",
      aheadBehind: { ahead: 1, behind: 0 },
    })
  );
  assert.equal(isHeadAlreadyPushed(form), false);
  assert.equal(needsAmendPushedWarning(form), false);
  assert.equal(needsAmendPushedConfirmation(form), false);
  assert.equal(canSubmitCommitConfirmed(form, 0), true);

  const submitting = {
    ...form,
    committing: true,
    pushing: true,
    pulling: true,
    fetching: true,
  };
  const cleared = clearCommitFormDraft(submitting);
  assert.equal(cleared.message, "");
  assert.equal(cleared.amend, false);
  assert.equal(cleared.error, null);
  assert.equal(cleared.headOid, form.headOid);
  assert.equal(cleared.committing, false);
  assert.equal(cleared.pushing, false);
  assert.equal(cleared.pulling, false);
  assert.equal(cleared.fetching, false);
});

test("operation outcome formatters describe prune, ff-only pull, safe push, and amend warnings", () => {
  const commit: CommitOutcome = {
    commitHash: "1234567890",
    shortHash: "1234567",
    branch: "feature/git",
    isProtectedBranch: false,
    message: "Committed 1234567 on feature/git.",
  };
  assert.equal(formatCommitOutcome(commit), "Committed 1234567 on feature/git.");

  const amendPushed: AmendOutcome = {
    ...commit,
    previousHeadOid: "abcdef123456",
    previousHeadPushed: true,
    wasPushed: true,
  };
  assert.match(formatAmendOutcome(amendPushed), /already pushed/i);
  assert.match(formatAmendOutcome(amendPushed), /force-push/i);

  const fetchOutcome: FetchOutcome = {
    branch: "feature/git",
    upstream: "origin/feature/git",
    aheadBehind: { ahead: 1, behind: 2 },
    updated: true,
    isProtectedBranch: false,
  };
  assert.match(formatFetchOutcome(fetchOutcome), /pruned/i);

  const pullOutcome: PullOutcome = {
    branch: "feature/git",
    upstream: "origin/feature/git",
    headOid: "abc",
    updated: false,
    isProtectedBranch: false,
  };
  assert.match(formatPullOutcome(pullOutcome), /up to date/i);

  const pushOutcome: PushOutcome = {
    branch: "feature/git",
    remote: "origin",
    upstreamRef: "refs/heads/feature/git",
    headOid: "abc",
    isProtectedBranch: false,
  };
  assert.match(formatPushOutcome(pushOutcome), /origin/);
});

test("project Git diff API helpers issue exact paths and query params", async () => {
  const calls: string[] = [];
  const origFetch = globalThis.fetch;
  globalThis.fetch = (async (input: string | URL | Request) => {
    calls.push(typeof input === "string" ? input : input.toString());
    return new Response(JSON.stringify({}), {
      status: 200,
      headers: { "Content-Type": "application/json" },
    });
  }) as typeof fetch;
  try {
    await getProjectGitChanges("proj/1");
    await getProjectGitFileDiff("proj/1", "src/app.ts", {
      group: "unstaged",
      oldPath: "src/old.ts",
    });
  } finally {
    globalThis.fetch = origFetch;
  }
  assert.deepEqual(calls, [
    "/api/projects/proj%2F1/git/diff",
    "/api/projects/proj%2F1/git/diff/file?path=src%2Fapp.ts&group=unstaged&oldPath=src%2Fold.ts",
  ]);
});
