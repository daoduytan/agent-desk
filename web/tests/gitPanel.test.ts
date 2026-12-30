import test from "node:test";
import assert from "node:assert/strict";
import {
  amendGitCommit,
  commitGitChanges,
  createGitBranch,
  deleteGitBranch,
  discardGitChanges,
  discardGitHunk,
  dropGitStash,
  fetchGitRemote,
  getGitCommitDiff,
  getGitStatus,
  listGitBranches,
  listGitGraph,
  listGitStashes,
  popGitStash,
  pullGit,
  pushGit,
  pushGitStash,
  renameGitBranch,
  stageGitChanges,
  stageGitHunk,
  switchGitBranch,
  unstageGitChanges,
  unstageGitHunk,
} from "../src/api.ts";
import {
  GIT_PANEL_TABS,
  formatAheadBehindBadge,
  formatDirtyTreeSummary,
  formatGitRelativeTime,
  formatGitStatusSummary,
  formatShortSha,
  gitPanelTabLabel,
  hashForGit,
  normalizeGitPanelTab,
  parseGitRouteFromHash,
} from "../src/lib/gitPanel.ts";
import type { DirtyWorkingTree } from "../src/types.ts";

test("git panel route parser handles #/git and all sub-tabs", () => {
  assert.deepEqual(parseGitRouteFromHash("#/git"), {
    open: true,
    tab: "changes",
  });
  assert.deepEqual(parseGitRouteFromHash("#/git/"), {
    open: true,
    tab: "changes",
  });
  assert.deepEqual(parseGitRouteFromHash("/#/git/graph"), {
    open: true,
    tab: "graph",
  });
  for (const tab of GIT_PANEL_TABS) {
    assert.deepEqual(parseGitRouteFromHash(`#/git/${tab}`), {
      open: true,
      tab,
    });
  }
  assert.deepEqual(parseGitRouteFromHash("#/git/branches?focus=local"), {
    open: true,
    tab: "branches",
  });
  assert.deepEqual(parseGitRouteFromHash("#/git/unknown-tab"), {
    open: true,
    tab: "changes",
  });
});

test("git panel route parser keeps legacy #/prs links working", () => {
  assert.deepEqual(parseGitRouteFromHash("#/prs"), {
    open: true,
    tab: "prs",
  });
  assert.deepEqual(parseGitRouteFromHash("#/prs?state=open"), {
    open: true,
    tab: "prs",
  });
  assert.deepEqual(parseGitRouteFromHash("#/prs/org%2Frepo/42"), {
    open: true,
    tab: "prs",
  });
});

test("git panel route parser ignores unrelated hashes", () => {
  assert.deepEqual(parseGitRouteFromHash("#/sessions"), {
    open: false,
    tab: "changes",
  });
  assert.deepEqual(parseGitRouteFromHash("#/extensions/skills"), {
    open: false,
    tab: "changes",
  });
  assert.deepEqual(parseGitRouteFromHash(""), {
    open: false,
    tab: "changes",
  });
  assert.deepEqual(parseGitRouteFromHash("not-a-hash"), {
    open: false,
    tab: "changes",
  });
});

test("git panel hash generation round-trips through the parser", () => {
  assert.equal(hashForGit(), "#/git/changes");
  for (const tab of GIT_PANEL_TABS) {
    const hash = hashForGit(tab);
    assert.equal(hash, `#/git/${tab}`);
    assert.deepEqual(parseGitRouteFromHash(hash), { open: true, tab });
  }
});

test("git panel tab labels and normalization", () => {
  assert.deepEqual(GIT_PANEL_TABS, [
    "changes",
    "graph",
    "branches",
    "stash",
    "prs",
  ]);
  assert.equal(gitPanelTabLabel("changes"), "Changes");
  assert.equal(gitPanelTabLabel("graph"), "Graph");
  assert.equal(gitPanelTabLabel("branches"), "Branches");
  assert.equal(gitPanelTabLabel("stash"), "Stash");
  assert.equal(gitPanelTabLabel("prs"), "Pull Requests");
  assert.equal(normalizeGitPanelTab("GRAPH"), "graph");
  assert.equal(normalizeGitPanelTab("pull-requests"), "prs");
  assert.equal(normalizeGitPanelTab(null), "changes");
  assert.equal(normalizeGitPanelTab("bogus"), "changes");
});

test("git panel formatters produce concise UI labels", () => {
  assert.equal(formatShortSha("abcdef1234567890"), "abcdef1");
  assert.equal(formatShortSha("abc", 7), "abc");
  assert.equal(formatAheadBehindBadge(0, 0), null);
  assert.equal(formatAheadBehindBadge(2, 1), "↑2 ↓1");

  const dirty: DirtyWorkingTree = {
    currentBranch: "main",
    targetBranch: "feature/x",
    stagedCount: 2,
    unstagedCount: 1,
    untrackedCount: 0,
    conflictedCount: 1,
  };
  assert.equal(
    formatDirtyTreeSummary(dirty),
    "Cannot switch to `feature/x` with dirty working tree (2 staged, 1 unstaged, 1 conflicted). Stash changes and switch?"
  );

  const now = 1_700_000_600_000;
  assert.equal(formatGitRelativeTime(1_700_000_000, now), "10m ago");
  assert.equal(formatGitRelativeTime(0, now), "");
  assert.equal(formatGitRelativeTime(null, now), "");
  assert.equal(formatGitRelativeTime(1_700_000_590, now), "just now");

  assert.equal(
    formatGitStatusSummary({
      repoRoot: "/repo",
      branch: "main",
      detachedHead: false,
      headOid: "abcdef1234567890",
      upstream: "origin/main",
      aheadBehind: { ahead: 1, behind: 0 },
      isDirty: true,
      stagedCount: 2,
      unstagedCount: 1,
      untrackedCount: 3,
      conflictedCount: 0,
      isProtectedBranch: true,
    }),
    "2 staged, 1 unstaged, 3 untracked"
  );
  assert.equal(
    formatGitStatusSummary({
      repoRoot: "/repo",
      branch: null,
      detachedHead: true,
      headOid: "",
      upstream: null,
      aheadBehind: { ahead: 0, behind: 0 },
      isDirty: false,
      stagedCount: 0,
      unstagedCount: 0,
      untrackedCount: 0,
      conflictedCount: 0,
      isProtectedBranch: false,
    }),
    "Clean"
  );
});

test("all 23 /api/projects/{id}/git/* client helpers issue exact methods, paths, and payloads", async () => {
  interface CapturedCall {
    url: string;
    method: string;
    rawBody: string | undefined;
  }
  const calls: CapturedCall[] = [];
  const origFetch = globalThis.fetch;
  globalThis.fetch = (async (
    input: string | URL | Request,
    init?: RequestInit
  ) => {
    const url = typeof input === "string" ? input : input.toString();
    calls.push({
      url,
      method: init?.method ?? "GET",
      rawBody: typeof init?.body === "string" ? init.body : undefined,
    });
    let body: unknown = { ok: true };
    if (url.endsWith("/git/status")) body = {};
    else if (url.endsWith("/git/branches") && (init?.method ?? "GET") === "GET") {
      body = { branches: [] };
    } else if (url.endsWith("/git/stash") && (init?.method ?? "GET") === "GET") {
      body = { stashes: [] };
    } else if (url.includes("/git/graph")) body = { commits: [] };
    return new Response(JSON.stringify(body), {
      status: 200,
      headers: { "Content-Type": "application/json" },
    });
  }) as typeof fetch;

  try {
    await getGitStatus("proj/1");
    await stageGitChanges("proj/1", { path: "a.ts" });
    await unstageGitChanges("proj/1", { all: true });
    await discardGitChanges("proj/1", "a.ts");
    await stageGitHunk("proj/1", "a.ts", {
      header: "@@ -1 +1 @@",
      lines: [],
    });
    await unstageGitHunk("proj/1", "a.ts", {
      header: "@@ -1 +1 @@",
      lines: [],
    });
    await discardGitHunk("proj/1", "a.ts", {
      header: "@@ -1 +1 @@",
      lines: [],
    });
    await commitGitChanges("proj/1", "feat: message");
    await amendGitCommit("proj/1", "fix: amended");
    await fetchGitRemote("proj/1");
    await pullGit("proj/1");
    await pushGit("proj/1");
    await listGitBranches("proj/1");
    await createGitBranch("proj/1", { name: "feature", startPoint: "main" });
    await switchGitBranch("proj/1", "feature");
    await renameGitBranch("proj/1", {
      oldName: "feature",
      newName: "feature-2",
    });
    await deleteGitBranch("proj/1", { name: "feature-2", force: true });
    await listGitStashes("proj/1");
    await pushGitStash("proj/1", {
      message: "wip",
      includeUntracked: true,
    });
    await popGitStash("proj/1", "stash@{0}");
    await dropGitStash("proj/1", "stash@{0}");
    await listGitGraph("proj/1", {
      limit: 20,
      skip: 10,
      ref: "main",
      search: "fix bug",
    });
    await getGitCommitDiff("proj/1", "abc/123");
  } finally {
    globalThis.fetch = origFetch;
  }

  assert.equal(calls.length, 23);
  assert.deepEqual(
    calls.map((c) => [c.method, c.url]),
    [
      ["GET", "/api/projects/proj%2F1/git/status"],
      ["POST", "/api/projects/proj%2F1/git/stage"],
      ["POST", "/api/projects/proj%2F1/git/unstage"],
      ["POST", "/api/projects/proj%2F1/git/discard"],
      ["POST", "/api/projects/proj%2F1/git/stage/hunk"],
      ["POST", "/api/projects/proj%2F1/git/unstage/hunk"],
      ["POST", "/api/projects/proj%2F1/git/discard/hunk"],
      ["POST", "/api/projects/proj%2F1/git/commit"],
      ["POST", "/api/projects/proj%2F1/git/commit/amend"],
      ["POST", "/api/projects/proj%2F1/git/fetch"],
      ["POST", "/api/projects/proj%2F1/git/pull"],
      ["POST", "/api/projects/proj%2F1/git/push"],
      ["GET", "/api/projects/proj%2F1/git/branches"],
      ["POST", "/api/projects/proj%2F1/git/branches"],
      ["POST", "/api/projects/proj%2F1/git/branches/switch"],
      ["POST", "/api/projects/proj%2F1/git/branches/rename"],
      ["POST", "/api/projects/proj%2F1/git/branches/delete"],
      ["GET", "/api/projects/proj%2F1/git/stash"],
      ["POST", "/api/projects/proj%2F1/git/stash/push"],
      ["POST", "/api/projects/proj%2F1/git/stash/pop"],
      ["POST", "/api/projects/proj%2F1/git/stash/drop"],
      [
        "GET",
        "/api/projects/proj%2F1/git/graph?limit=20&skip=10&ref=main&search=fix+bug",
      ],
      ["GET", "/api/projects/proj%2F1/git/commits/abc%2F123/diff"],
    ]
  );

  assert.equal(calls[1].rawBody, '{"path":"a.ts"}');
  assert.equal(calls[2].rawBody, '{"all":true}');
  assert.equal(calls[3].rawBody, '{"path":"a.ts"}');
  assert.equal(
    calls[4].rawBody,
    '{"path":"a.ts","hunk":{"header":"@@ -1 +1 @@","lines":[]}}'
  );
  assert.equal(calls[7].rawBody, '{"message":"feat: message"}');
  assert.equal(calls[8].rawBody, '{"message":"fix: amended"}');
  assert.equal(calls[9].rawBody, undefined);
  assert.equal(calls[10].rawBody, undefined);
  assert.equal(calls[11].rawBody, undefined);
  assert.equal(
    calls[13].rawBody,
    '{"name":"feature","startPoint":"main"}'
  );
  assert.equal(calls[14].rawBody, '{"name":"feature"}');
  assert.equal(
    calls[15].rawBody,
    '{"oldName":"feature","newName":"feature-2"}'
  );
  assert.equal(calls[16].rawBody, '{"name":"feature-2","force":true}');
  assert.equal(
    calls[18].rawBody,
    '{"message":"wip","includeUntracked":true}'
  );
  assert.equal(calls[19].rawBody, '{"ref":"stash@{0}"}');
  assert.equal(calls[20].rawBody, '{"ref":"stash@{0}"}');
});

test("switchGitBranch returns dirtyTree payload on 409 and throws on other errors", async () => {
  const origFetch = globalThis.fetch;
  const dirty: DirtyWorkingTree = {
    currentBranch: "main",
    targetBranch: "feature",
    stagedCount: 1,
    unstagedCount: 0,
    untrackedCount: 0,
    conflictedCount: 0,
  };
  try {
    globalThis.fetch = (async () =>
      new Response(
        JSON.stringify({
          error: "working tree has uncommitted changes",
          code: "dirty_working_tree",
          status: "dirtyTree",
          dirty,
        }),
        { status: 409, headers: { "Content-Type": "application/json" } }
      )) as typeof fetch;
    const result = await switchGitBranch("proj", "feature");
    assert.equal(result.status, "dirtyTree");
    if (result.status === "dirtyTree") {
      assert.deepEqual(result.dirty, dirty);
    }

    globalThis.fetch = (async () =>
      new Response(
        JSON.stringify({ error: "branch not found", code: "git_error" }),
        { status: 400, headers: { "Content-Type": "application/json" } }
      )) as typeof fetch;
    await assert.rejects(() => switchGitBranch("proj", "missing"), {
      name: "ApiRequestError",
    });
  } finally {
    globalThis.fetch = origFetch;
  }
});
