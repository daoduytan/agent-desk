import test from "node:test";
import assert from "node:assert/strict";
import {
  buildStashPushInput,
  canConfirmStashDrop,
  normalizeStashMessage,
  stashDropPrompt,
  stashEntryShortOid,
  stashEntrySummary,
  stashPushOutcomeMessage,
} from "../src/lib/gitStash.ts";
import type { StashEntry } from "../src/types.ts";

const entry: StashEntry = {
  index: 0,
  reference: "stash@{0}",
  branch: "feature/git",
  message: "WIP on graph work",
  oid: "abcdef1234567890",
  timestamp: 1_700_000_000,
  date: "2026-12-30T10:15:00Z",
};

test("stash message normalization and push input builder", () => {
  assert.equal(normalizeStashMessage("  wip graph  "), "wip graph");
  assert.equal(normalizeStashMessage("   "), undefined);
  assert.deepEqual(buildStashPushInput("  wip graph  ", true), {
    message: "wip graph",
    includeUntracked: true,
  });
  assert.deepEqual(buildStashPushInput("   ", false), {
    includeUntracked: false,
  });
});

test("stash entry formatting and drop confirmation guard", () => {
  assert.equal(stashEntryShortOid("abcdef1234567890"), "abcdef1");
  assert.equal(stashEntryShortOid("abc", 7), "abc");
  assert.equal(
    stashEntrySummary(entry),
    "stash@{0} · feature/git · WIP on graph work"
  );
  assert.equal(
    stashEntrySummary({ ...entry, branch: null }),
    "stash@{0} · WIP on graph work"
  );
  assert.equal(
    stashDropPrompt(entry),
    "Drop stash@{0} (WIP on graph work)? This cannot be undone."
  );
  assert.equal(canConfirmStashDrop(false, false), false);
  assert.equal(canConfirmStashDrop(true, false), true);
  assert.equal(canConfirmStashDrop(true, true), false);
});

test("stash push outcome messages handle saved and nothing-to-save", () => {
  assert.deepEqual(stashPushOutcomeMessage(true, "stash@{0}"), {
    ok: true,
    message: "Saved stash@{0}.",
  });
  assert.deepEqual(stashPushOutcomeMessage(true, null), {
    ok: true,
    message: "Saved changes to stash.",
  });
  assert.deepEqual(stashPushOutcomeMessage(false, null), {
    ok: false,
    message: "No local changes to save.",
  });
});
