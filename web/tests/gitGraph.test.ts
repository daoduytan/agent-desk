import test from "node:test";
import assert from "node:assert/strict";
import {
  GRAPH_LANE_PADDING_PX,
  GRAPH_LANE_WIDTH_PX,
  buildGraphQuery,
  buildGraphRowGeometry,
  classifyDiffLine,
  classifyRefBadge,
  computeIncomingLanes,
  filterDiffForFile,
  formatRefBadgeLabel,
  formatShortParents,
  graphCanvasWidth,
  graphHasActiveFilters,
  graphLaneCenterX,
  graphLaneColor,
  graphMaxActiveLanes,
  graphPageHasMore,
  mergeGraphRows,
} from "../src/lib/gitGraph.ts";
import type { CommitGraphRow, CommitRefBadge } from "../src/types.ts";

// Canonical incoming-lane derivation matches crates/app/src/git_panel_state.rs:
// the lanes entering row N come from the outgoing edges of row N-1.

function row(
  sha: string,
  lane: number,
  overrides: Partial<CommitGraphRow> = {}
): CommitGraphRow {
  return {
    entry: {
      sha,
      shortSha: sha.slice(0, 7),
      parents: lane === 0 ? [] : ["parent"],
      subject: `commit ${sha}`,
      author: "Tester",
      authorEmail: "tester@example.com",
      timestamp: 1_700_000_000,
      date: "2026-12-30T10:15:00Z",
      refs: [],
    },
    lane,
    colorIndex: lane,
    activeLanes: lane + 1,
    edges: [
      {
        fromLane: lane,
        toLane: lane,
        colorIndex: lane,
        isMerge: false,
        isPassThrough: false,
      },
    ],
    ...overrides,
  };
}

test("graph lane geometry helpers match the desktop layout", () => {
  assert.equal(graphCanvasWidth(0), GRAPH_LANE_PADDING_PX * 2 + GRAPH_LANE_WIDTH_PX);
  assert.equal(graphCanvasWidth(3), GRAPH_LANE_PADDING_PX * 2 + 3 * GRAPH_LANE_WIDTH_PX);
  assert.equal(graphLaneCenterX(0), GRAPH_LANE_PADDING_PX + GRAPH_LANE_WIDTH_PX / 2);
  assert.equal(
    graphLaneCenterX(2),
    GRAPH_LANE_PADDING_PX + 2.5 * GRAPH_LANE_WIDTH_PX
  );
  assert.match(graphLaneColor(0), /^#[0-9a-f]{6}$/i);
  assert.equal(graphLaneColor(0), graphLaneColor(8));
  assert.notEqual(graphLaneColor(0), graphLaneColor(1));
});

test("graphMaxActiveLanes and computeIncomingLanes derive lane layout", () => {
  const rows: CommitGraphRow[] = [
    row("a", 0, {
      activeLanes: 1,
      edges: [
        {
          fromLane: 0,
          toLane: 1,
          colorIndex: 2,
          isMerge: false,
          isPassThrough: false,
        },
      ],
    }),
    row("b", 1, {
      activeLanes: 2,
      edges: [
        {
          fromLane: 1,
          toLane: 0,
          colorIndex: 1,
          isMerge: true,
          isPassThrough: false,
        },
        {
          fromLane: 0,
          toLane: 0,
          colorIndex: 0,
          isMerge: false,
          isPassThrough: true,
        },
      ],
    }),
  ];
  assert.equal(graphMaxActiveLanes(rows), 2);
  assert.equal(graphMaxActiveLanes([]), 1);
  assert.deepEqual(computeIncomingLanes(rows), [
    [],
    [{ lane: 1, colorIndex: 2 }],
  ]);
});

test("buildGraphRowGeometry produces incoming, pass-through, curved merge edges, and node", () => {
  const rows: CommitGraphRow[] = [
    row("a", 0, {
      activeLanes: 2,
      edges: [
        {
          fromLane: 0,
          toLane: 0,
          colorIndex: 0,
          isMerge: false,
          isPassThrough: false,
        },
        {
          fromLane: 1,
          toLane: 1,
          colorIndex: 1,
          isMerge: false,
          isPassThrough: true,
        },
      ],
    }),
    row("b", 0, {
      activeLanes: 2,
      edges: [
        {
          fromLane: 0,
          toLane: 1,
          colorIndex: 0,
          isMerge: true,
          isPassThrough: false,
        },
      ],
    }),
  ];
  const incoming = computeIncomingLanes(rows);
  const geo = buildGraphRowGeometry(rows[0], incoming[0], 80);
  assert.equal(geo.incomingLines.length, 0);
  assert.equal(geo.passThroughLines.length, 1);
  assert.equal(geo.passThroughLines[0].x, graphLaneCenterX(1));
  assert.equal(geo.edgePaths.length, 1);
  assert.equal(geo.node.cx, graphLaneCenterX(0));
  assert.equal(geo.node.cy, 40);
  assert.equal(geo.node.isMerge, false);
  assert.equal(geo.node.ring, false);

  const mergeGeo = buildGraphRowGeometry(rows[1], incoming[1], 80);
  assert.equal(mergeGeo.incomingLines.length, 2);
  assert.equal(mergeGeo.incomingLines[0].x, graphLaneCenterX(0));
  assert.equal(mergeGeo.incomingLines[1].x, graphLaneCenterX(1));
  assert.equal(mergeGeo.edgePaths.length, 1);
  assert.match(mergeGeo.edgePaths[0].d, /^M .* C /);
  assert.equal(mergeGeo.edgePaths[0].isMerge, true);
  assert.equal(mergeGeo.node.ring, true);
});

test("mergeGraphRows deduplicates by sha and graph page/hasMore helpers behave", () => {
  const first = [row("a", 0), row("b", 0)];
  const merged = mergeGraphRows(first, [row("b", 0), row("c", 0)]);
  assert.deepEqual(
    merged.map((r) => r.entry.sha),
    ["a", "b", "c"]
  );
  assert.equal(graphPageHasMore(30, 30), true);
  assert.equal(graphPageHasMore(29, 30), false);
  assert.equal(graphPageHasMore(0, 30), false);
  assert.equal(graphPageHasMore(1, 0), false);
});

test("graph query builder and filter guards trim/skip empty values", () => {
  assert.deepEqual(
    buildGraphQuery({
      limit: 30,
      skip: 60,
      ref: " main ",
      search: " fix ",
    }),
    { limit: 30, skip: 60, ref: "main", search: "fix" }
  );
  assert.deepEqual(
    buildGraphQuery({ limit: 30, skip: 0, ref: "  ", search: "" }),
    { limit: 30, skip: 0 }
  );
  assert.equal(graphHasActiveFilters({ ref: "main", search: undefined }), true);
  assert.equal(graphHasActiveFilters({ ref: " ", search: "" }), false);
});

test("ref badges classify current/head/local/remote/tag/stash/other and format labels", () => {
  const badge = (overrides: Partial<CommitRefBadge>): CommitRefBadge => ({
    kind: "localBranch",
    label: "main",
    isCurrent: false,
    ...overrides,
  });
  assert.equal(
    classifyRefBadge(badge({ kind: "localBranch", isCurrent: true })),
    "head"
  );
  assert.equal(classifyRefBadge(badge({ kind: "head", label: "HEAD" })), "head");
  assert.equal(classifyRefBadge(badge({})), "localBranch");
  assert.equal(
    classifyRefBadge(badge({ kind: "remoteBranch", label: "origin/main" })),
    "remoteBranch"
  );
  assert.equal(classifyRefBadge(badge({ kind: "tag", label: "v1" })), "tag");
  assert.equal(classifyRefBadge(badge({ kind: "stash", label: "stash" })), "stash");
  assert.equal(classifyRefBadge(badge({ kind: "other", label: "x" })), "other");

  assert.equal(
    formatRefBadgeLabel(badge({ kind: "localBranch", label: "main", isCurrent: true })),
    "HEAD → main"
  );
  assert.equal(
    formatRefBadgeLabel(badge({ kind: "remoteBranch", label: "origin/main" })),
    "origin/main"
  );
  assert.equal(formatRefBadgeLabel(badge({ kind: "tag", label: "v1" })), "v1");
});

test("diff helpers classify lines, filter file sections, and format parents", () => {
  assert.equal(classifyDiffLine("diff --git a/x b/x"), "fileHeader");
  assert.equal(classifyDiffLine("@@ -1 +1 @@"), "hunkHeader");
  assert.equal(classifyDiffLine("+added"), "added");
  assert.equal(classifyDiffLine("-deleted"), "deleted");
  assert.equal(classifyDiffLine(" context"), "context");

  const diff = [
    "diff --git a/a.txt b/a.txt",
    "@@ -1 +1 @@",
    "-old a",
    "+new a",
    "diff --git a/b.txt b/b.txt",
    "@@ -1 +1 @@",
    "+new b",
    "",
  ].join("\n");
  assert.equal(
    filterDiffForFile(diff, "a.txt"),
    [
      "diff --git a/a.txt b/a.txt",
      "@@ -1 +1 @@",
      "-old a",
      "+new a",
      "",
    ].join("\n")
  );
  assert.equal(filterDiffForFile(diff, ""), diff);
  assert.equal(formatShortParents([]), "None (root commit)");
  assert.equal(
    formatShortParents(["abcdef1234567890", "1234567890abcdef"]),
    "abcdef1, 1234567"
  );
});
