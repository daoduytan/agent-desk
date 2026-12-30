import type {
  CommitGraphRow,
  CommitRefBadge,
  CommitRefKind,
  GitGraphQuery,
} from "../types.ts";

/** Horizontal spacing per commit graph lane column in pixels. */
export const GRAPH_LANE_WIDTH_PX = 16;
/** Left/right padding around commit graph lanes in pixels. */
export const GRAPH_LANE_PADDING_PX = 10;

/** Deterministic palette matching the desktop commit graph lanes. */
export const GRAPH_LANE_COLORS: readonly string[] = [
  "#3b82f6",
  "#10b981",
  "#f59e0b",
  "#a855f7",
  "#ec4899",
  "#06b6d4",
  "#f97316",
  "#84cc16",
];

export type GraphRefBadgeClass =
  | "head"
  | "localBranch"
  | "remoteBranch"
  | "tag"
  | "stash"
  | "other";

export type DiffLineKind =
  | "fileHeader"
  | "hunkHeader"
  | "added"
  | "deleted"
  | "context";

export interface IncomingLane {
  lane: number;
  colorIndex: number;
}

export interface GraphLineGeometry {
  x: number;
  color: string;
}

export interface GraphEdgePathGeometry {
  d: string;
  color: string;
  isMerge: boolean;
}

export interface GraphNodeGeometry {
  cx: number;
  cy: number;
  color: string;
  isMerge: boolean;
  ring: boolean;
}

export interface GraphRowGeometry {
  incomingLines: GraphLineGeometry[];
  passThroughLines: GraphLineGeometry[];
  edgePaths: GraphEdgePathGeometry[];
  node: GraphNodeGeometry;
}

export function graphLaneColor(colorIndex: number): string {
  const palette = GRAPH_LANE_COLORS;
  const index =
    Number.isFinite(colorIndex) && colorIndex > 0
      ? Math.trunc(colorIndex) % palette.length
      : 0;
  return palette[index] ?? palette[0] ?? "#3b82f6";
}

export function graphCanvasWidth(activeLanes: number): number {
  const lanes = Math.max(1, Math.trunc(activeLanes) || 0);
  return GRAPH_LANE_PADDING_PX * 2 + lanes * GRAPH_LANE_WIDTH_PX;
}

export function graphLaneCenterX(lane: number): number {
  const safeLane = Math.max(0, Math.trunc(lane) || 0);
  return GRAPH_LANE_PADDING_PX + (safeLane + 0.5) * GRAPH_LANE_WIDTH_PX;
}

export function graphMaxActiveLanes(rows: readonly CommitGraphRow[]): number {
  let max = 1;
  for (const row of rows) {
    if (row.activeLanes > max) max = row.activeLanes;
  }
  return max;
}

export function computeIncomingLanes(
  rows: readonly CommitGraphRow[]
): IncomingLane[][] {
  const incoming: IncomingLane[][] = [];
  for (let idx = 0; idx < rows.length; idx += 1) {
    if (idx === 0) {
      incoming.push([]);
      continue;
    }
    const prev = rows[idx - 1];
    const lanes: IncomingLane[] = [];
    if (prev) {
      for (const edge of prev.edges) {
        if (!lanes.some((entry) => entry.lane === edge.toLane)) {
          lanes.push({
            lane: edge.toLane,
            colorIndex: edge.colorIndex,
          });
        }
      }
    }
    incoming.push(lanes);
  }
  return incoming;
}

function edgePath(
  fromX: number,
  toX: number,
  startY: number,
  endY: number
): string {
  if (fromX === toX) {
    return `M ${fromX} ${startY} L ${toX} ${endY}`;
  }
  const midY = startY + (endY - startY) / 2;
  return `M ${fromX} ${startY} C ${fromX} ${midY}, ${toX} ${midY}, ${toX} ${endY}`;
}

export function buildGraphRowGeometry(
  row: CommitGraphRow,
  incoming: readonly IncomingLane[],
  rowHeight: number
): GraphRowGeometry {
  const height = Math.max(1, rowHeight);
  const centerY = height / 2;
  const nodeX = graphLaneCenterX(row.lane);
  const nodeColor = graphLaneColor(row.colorIndex);

  const incomingLines = incoming.map((entry) => ({
    x: graphLaneCenterX(entry.lane),
    color: graphLaneColor(entry.colorIndex),
  }));

  const passThroughLines: GraphLineGeometry[] = [];
  const edgePaths: GraphEdgePathGeometry[] = [];

  for (const edge of row.edges) {
    const color = graphLaneColor(edge.colorIndex);
    if (edge.isPassThrough) {
      passThroughLines.push({
        x: graphLaneCenterX(edge.fromLane),
        color,
      });
      continue;
    }
    const fromX = graphLaneCenterX(edge.fromLane);
    const toX = graphLaneCenterX(edge.toLane);
    const startY = edge.fromLane === row.lane ? centerY : 0;
    edgePaths.push({
      d: edgePath(fromX, toX, startY, height),
      color,
      isMerge: edge.isMerge,
    });
  }

  const isMerge =
    row.entry.parents.length > 1 || row.edges.some((edge) => edge.isMerge);

  return {
    incomingLines,
    passThroughLines,
    edgePaths,
    node: {
      cx: nodeX,
      cy: centerY,
      color: nodeColor,
      isMerge,
      ring: isMerge,
    },
  };
}

export function mergeGraphRows(
  existing: readonly CommitGraphRow[],
  incoming: readonly CommitGraphRow[]
): CommitGraphRow[] {
  const merged = [...existing];
  const seen = new Set(existing.map((row) => row.entry.sha));
  for (const row of incoming) {
    if (seen.has(row.entry.sha)) continue;
    seen.add(row.entry.sha);
    merged.push(row);
  }
  return merged;
}

export function graphPageHasMore(
  receivedCount: number,
  pageSize: number
): boolean {
  return pageSize > 0 && receivedCount >= pageSize;
}

export function buildGraphQuery(query: {
  limit?: number;
  skip?: number;
  ref?: string;
  search?: string;
}): GitGraphQuery {
  const result: GitGraphQuery = {};
  if (query.limit !== undefined && Number.isFinite(query.limit)) {
    result.limit = query.limit;
  }
  if (query.skip !== undefined && Number.isFinite(query.skip)) {
    result.skip = query.skip;
  }
  const ref = query.ref?.trim();
  if (ref) result.ref = ref;
  const search = query.search?.trim();
  if (search) result.search = search;
  return result;
}

export function graphHasActiveFilters(query: {
  ref?: string | null;
  search?: string | null;
}): boolean {
  return Boolean(query.ref?.trim() || query.search?.trim());
}

export function classifyRefBadge(badge: CommitRefBadge): GraphRefBadgeClass {
  if (badge.kind === "head" || badge.isCurrent) return "head";
  const known: readonly CommitRefKind[] = [
    "localBranch",
    "remoteBranch",
    "tag",
    "stash",
    "other",
  ];
  return known.includes(badge.kind) ? badge.kind : "other";
}

export function formatRefBadgeLabel(badge: CommitRefBadge): string {
  if (badge.kind === "localBranch" && badge.isCurrent) {
    return `HEAD → ${badge.label}`;
  }
  return badge.label;
}

export function classifyDiffLine(line: string): DiffLineKind {
  if (
    line.startsWith("diff --git ") ||
    line.startsWith("index ") ||
    line.startsWith("--- ") ||
    line.startsWith("+++ ") ||
    line.startsWith("new file mode ") ||
    line.startsWith("deleted file mode ") ||
    line.startsWith("similarity index ") ||
    line.startsWith("rename from ") ||
    line.startsWith("rename to ") ||
    line.startsWith("Binary files ")
  ) {
    return "fileHeader";
  }
  if (line.startsWith("@@ ")) return "hunkHeader";
  if (line.startsWith("+")) return "added";
  if (line.startsWith("-")) return "deleted";
  return "context";
}

export function filterDiffForFile(fullDiff: string, filePath: string): string {
  const target = filePath.trim();
  if (!target) return fullDiff;
  const suffixA = ` a/${target}`;
  const suffixB = ` b/${target}`;
  let collecting = false;
  let out = "";
  const lines = fullDiff.split("\n");
  for (let idx = 0; idx < lines.length; idx += 1) {
    const rawLine = lines[idx] ?? "";
    const stripped = rawLine.replace(/\r+$/, "");
    if (stripped.startsWith("diff --git ")) {
      const matches =
        stripped.endsWith(suffixB) ||
        (() => {
          const split = stripped.split(" b/");
          if (split.length < 2) return false;
          const lhs = split[0] ?? "";
          const rhs = split.slice(1).join(" b/");
          return lhs.endsWith(suffixA) || rhs === target;
        })();
      if (matches) {
        collecting = true;
      } else if (collecting) {
        break;
      }
    }
    if (collecting) {
      out += rawLine;
      if (idx < lines.length - 1) out += "\n";
    }
  }
  return out;
}

export function formatShortParents(parents: readonly string[]): string {
  if (parents.length === 0) return "None (root commit)";
  return parents.map((sha) => sha.slice(0, 7)).join(", ");
}
