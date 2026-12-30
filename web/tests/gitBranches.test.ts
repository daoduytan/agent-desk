import test from "node:test";
import assert from "node:assert/strict";
import {
  buildStashAndSwitchMessage,
  canConfirmForceDelete,
  canDeleteGitBranch,
  deleteBranchForceFlag,
  filterGitBranches,
  groupGitBranches,
  isUnmergedDeleteError,
  validateBranchNameInput,
  validateBranchRename,
} from "../src/lib/gitBranches.ts";
import type { BranchInfo } from "../src/types.ts";

function branch(name: string, overrides: Partial<BranchInfo> = {}): BranchInfo {
  return {
    name,
    isCurrent: false,
    isRemote: false,
    upstream: null,
    aheadBehind: { ahead: 0, behind: 0 },
    lastCommitOid: "abcdef1234567890",
    lastCommitSubject: "feat: latest",
    isProtected: false,
    ...overrides,
  };
}

test("groupGitBranches separates local and remote lists", () => {
  const grouped = groupGitBranches([
    branch("main", { isCurrent: true, isProtected: true }),
    branch("origin/main", { isRemote: true }),
    branch("feature/x"),
  ]);
  assert.deepEqual(
    grouped.local.map((b) => b.name),
    ["main", "feature/x"]
  );
  assert.deepEqual(
    grouped.remote.map((b) => b.name),
    ["origin/main"]
  );
});

test("filterGitBranches matches case-insensitive substrings and trims query", () => {
  const branches = [
    branch("main"),
    branch("feature/Git-Graph"),
    branch("origin/feature/Git-Graph", { isRemote: true }),
  ];
  assert.equal(filterGitBranches(branches, "").length, 3);
  assert.deepEqual(
    filterGitBranches(branches, "  git-").map((b) => b.name),
    ["feature/Git-Graph", "origin/feature/Git-Graph"]
  );
  assert.deepEqual(filterGitBranches(branches, "nope"), []);
});

test("validateBranchNameInput rejects invalid git branch names and accepts valid ones", () => {
  assert.equal(validateBranchNameInput("feature/new-tab"), null);
  assert.equal(validateBranchNameInput("fix_1.2"), null);
  assert.equal(
    validateBranchNameInput("   "),
    "Branch name is required."
  );
  assert.equal(
    validateBranchNameInput("HEAD"),
    "Branch name cannot be HEAD or @."
  );
  assert.equal(
    validateBranchNameInput("@"),
    "Branch name cannot be HEAD or @."
  );
  assert.equal(
    validateBranchNameInput("-bad"),
    'Branch name cannot start with "-".'
  );
  assert.equal(
    validateBranchNameInput("has space"),
    "Branch name cannot contain whitespace or control characters."
  );
  for (const bad of [
    "a..b",
    "a@{b",
    "a~b",
    "a^b",
    "a:b",
    "a?b",
    "a*b",
    "a[b",
    "a\\b",
    "/leading",
    "trailing/",
    "double//slash",
    "/.hidden",
    "trailing.",
    "trailing.lock",
  ]) {
    assert.notEqual(validateBranchNameInput(bad), null, `expected ${bad} invalid`);
  }
});

test("validateBranchRename guards empty, unchanged, and invalid new names", () => {
  assert.equal(validateBranchRename("feat/old", "feat/new"), null);
  assert.equal(
    validateBranchRename("feat/old", "  feat/old  "),
    "New branch name must be different from the current name."
  );
  assert.equal(
    validateBranchRename("feat/old", "   "),
    "Branch name is required."
  );
  assert.equal(
    validateBranchRename("feat/old", "bad..name"),
    "Invalid branch name."
  );
  assert.equal(
    validateBranchRename("", "feat/new"),
    "Original branch name is required."
  );
});

test("delete guards block current, remote, and require explicit -D confirmation", () => {
  assert.deepEqual(
    canDeleteGitBranch({ name: "main", isCurrent: true, isRemote: false }),
    { allowed: false, reason: "Cannot delete the currently checked-out branch." }
  );
  assert.deepEqual(
    canDeleteGitBranch({ name: "origin/main", isCurrent: false, isRemote: true }),
    { allowed: false, reason: "Cannot delete a remote-tracking branch." }
  );
  assert.deepEqual(
    canDeleteGitBranch({ name: "feature/x", isCurrent: false, isRemote: false }),
    { allowed: true, reason: null }
  );

  assert.equal(deleteBranchForceFlag(false, false), "-d");
  assert.equal(deleteBranchForceFlag(false, true), "-d");
  assert.equal(deleteBranchForceFlag(true, false), "-d");
  assert.equal(deleteBranchForceFlag(true, true), "-D");
  assert.equal(canConfirmForceDelete(true, false, false), false);
  assert.equal(canConfirmForceDelete(true, true, false), true);
  assert.equal(canConfirmForceDelete(true, true, true), false);
  assert.equal(canConfirmForceDelete(false, true, false), false);
});

test("unmerged delete error detection and stash-and-switch message", () => {
  assert.equal(
    isUnmergedDeleteError(
      "error: The branch 'feature/x' is not fully merged.\nIf you are sure..."
    ),
    true
  );
  assert.equal(isUnmergedDeleteError("not merged"), true);
  assert.equal(isUnmergedDeleteError("something else"), false);
  assert.equal(
    buildStashAndSwitchMessage("feature/x"),
    "auto-stash before switching to feature/x"
  );
});
