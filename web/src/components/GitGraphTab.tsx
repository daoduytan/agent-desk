import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
} from "react";
import {
  formatApiError,
  getGitCommitDiff,
  listGitBranches,
  listGitGraph,
} from "../api";
import { changeStatusBadge } from "../lib/gitChanges";
import { groupGitBranches } from "../lib/gitBranches";
import {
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
  graphMaxActiveLanes,
  graphPageHasMore,
  mergeGraphRows,
} from "../lib/gitGraph";
import { formatGitRelativeTime, formatShortSha } from "../lib/gitPanel";
import type {
  BranchInfo,
  CommitDiff,
  CommitGraphRow,
  CommitRefBadge,
} from "../types";

const GRAPH_PAGE_SIZE = 30;
const GRAPH_ROW_HEIGHT = 64;

interface GitGraphTabProps {
  projectId: string | null;
  refreshSignal?: number;
}

interface CommitDiffState {
  loading: boolean;
  error: string | null;
  data: CommitDiff | null;
}

function RefBadge({ badge }: { badge: CommitRefBadge }) {
  const style = classifyRefBadge(badge);
  return (
    <span className={`git-ref-badge git-ref-badge--${style}`}>
      {formatRefBadgeLabel(badge)}
    </span>
  );
}

export function GitGraphTab({
  projectId,
  refreshSignal = 0,
}: GitGraphTabProps) {
  const [rows, setRows] = useState<CommitGraphRow[]>([]);
  const [branches, setBranches] = useState<BranchInfo[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [hasMore, setHasMore] = useState(false);

  const [refFilter, setRefFilter] = useState("");
  const [searchInput, setSearchInput] = useState("");
  const [searchFilter, setSearchFilter] = useState("");

  const [selectedSha, setSelectedSha] = useState<string | null>(null);
  const [selectedFile, setSelectedFile] = useState<string | null>(null);
  const [diffState, setDiffState] = useState<CommitDiffState>({
    loading: false,
    error: null,
    data: null,
  });

  const loadSeqRef = useRef(0);
  const diffSeqRef = useRef(0);
  const nextSkipRef = useRef(0);

  const fetchFirstPage = useCallback(async () => {
    if (!projectId) {
      setRows([]);
      setHasMore(false);
      setError(null);
      setLoading(false);
      nextSkipRef.current = 0;
      return;
    }
    const seq = ++loadSeqRef.current;
    setLoading(true);
    setError(null);
    setLoadingMore(false);
    nextSkipRef.current = 0;
    try {
      const page = await listGitGraph(
        projectId,
        buildGraphQuery({
          limit: GRAPH_PAGE_SIZE,
          skip: 0,
          ref: refFilter,
          search: searchFilter,
        })
      );
      if (seq !== loadSeqRef.current) return;
      setRows(page);
      setHasMore(graphPageHasMore(page.length, GRAPH_PAGE_SIZE));
      nextSkipRef.current = page.length;
    } catch (err) {
      if (seq !== loadSeqRef.current) return;
      setRows([]);
      setHasMore(false);
      setError(
        formatApiError(err, "Unable to load the commit graph for this project.")
      );
    } finally {
      if (seq === loadSeqRef.current) setLoading(false);
    }
  }, [projectId, refFilter, searchFilter]);

  useEffect(() => {
    setSelectedSha(null);
    setSelectedFile(null);
    setDiffState({ loading: false, error: null, data: null });
    setRows([]);
    void fetchFirstPage();
  }, [fetchFirstPage, refreshSignal]);

  useEffect(() => {
    if (!projectId) {
      setBranches([]);
      return;
    }
    let cancelled = false;
    void listGitBranches(projectId)
      .then((list) => {
        if (!cancelled) setBranches(list);
      })
      .catch(() => {
        if (!cancelled) setBranches([]);
      });
    return () => {
      cancelled = true;
    };
  }, [projectId, refreshSignal]);

  const branchGroups = useMemo(() => groupGitBranches(branches), [branches]);

  const maxLanes = useMemo(() => graphMaxActiveLanes(rows), [rows]);
  const laneCanvasWidth = graphCanvasWidth(maxLanes);
  const incoming = useMemo(() => computeIncomingLanes(rows), [rows]);

  const activeFilters = graphHasActiveFilters({
    ref: refFilter,
    search: searchFilter,
  });

  const selectedRow = useMemo(
    () => rows.find((row) => row.entry.sha === selectedSha) ?? null,
    [rows, selectedSha]
  );

  const handleSelectCommit = useCallback(
    async (row: CommitGraphRow) => {
      const sha = row.entry.sha;
      if (selectedSha === sha) {
        diffSeqRef.current += 1;
        setSelectedSha(null);
        setSelectedFile(null);
        setDiffState({ loading: false, error: null, data: null });
        return;
      }
      setSelectedSha(sha);
      setSelectedFile(null);
      if (!projectId) return;
      const seq = ++diffSeqRef.current;
      setDiffState({ loading: true, error: null, data: null });
      try {
        const detail = await getGitCommitDiff(projectId, sha);
        if (seq !== diffSeqRef.current) return;
        setDiffState({ loading: false, error: null, data: detail });
      } catch (err) {
        if (seq !== diffSeqRef.current) return;
        setDiffState({
          loading: false,
          error: formatApiError(err, "Unable to load the commit diff."),
          data: null,
        });
      }
    },
    [projectId, selectedSha]
  );

  const closeDrawer = useCallback(() => {
    diffSeqRef.current += 1;
    setSelectedSha(null);
    setSelectedFile(null);
    setDiffState({ loading: false, error: null, data: null });
  }, []);

  useEffect(() => {
    if (!selectedSha) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") closeDrawer();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [selectedSha, closeDrawer]);

  const handleSearchSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    setSearchFilter(searchInput.trim());
  };

  const handleClearFilters = () => {
    setSearchInput("");
    setSearchFilter("");
    setRefFilter("");
  };

  const handleLoadMore = async () => {
    if (!projectId || loadingMore || loading || !hasMore) return;
    const seq = loadSeqRef.current;
    setLoadingMore(true);
    setError(null);
    try {
      const page = await listGitGraph(
        projectId,
        buildGraphQuery({
          limit: GRAPH_PAGE_SIZE,
          skip: nextSkipRef.current,
          ref: refFilter,
          search: searchFilter,
        })
      );
      if (seq !== loadSeqRef.current) return;
      setRows((prev) => mergeGraphRows(prev, page));
      setHasMore(graphPageHasMore(page.length, GRAPH_PAGE_SIZE));
      nextSkipRef.current += page.length;
    } catch (err) {
      if (seq !== loadSeqRef.current) return;
      setError(formatApiError(err, "Unable to load more commits."));
    } finally {
      if (seq === loadSeqRef.current) setLoadingMore(false);
    }
  };

  if (!projectId) {
    return (
      <div className="git-graph-view">
        <div className="empty-state">
          <p className="empty-state-title">Select a project</p>
          <p className="empty-state-desc">
            Choose a project above to browse its commit history.
          </p>
        </div>
      </div>
    );
  }

  const detail = diffState.data;
  const commitSubject =
    detail?.subject ?? selectedRow?.entry.subject ?? "Commit";
  const commitSha = detail?.sha ?? selectedRow?.entry.sha ?? "";
  const commitParents = detail?.parents ?? selectedRow?.entry.parents ?? [];
  const commitAuthor = detail?.author ?? selectedRow?.entry.author ?? "";
  const commitEmail =
    detail?.authorEmail ?? selectedRow?.entry.authorEmail ?? "";
  const commitTimestamp =
    detail?.timestamp ?? selectedRow?.entry.timestamp ?? 0;
  const commitDate = detail?.date ?? selectedRow?.entry.date ?? "";
  const commitRefs = detail?.refs ?? selectedRow?.entry.refs ?? [];

  const selectedDiffText = detail
    ? selectedFile
      ? filterDiffForFile(detail.diff, selectedFile)
      : detail.diff
    : "";
  const diffLines = selectedDiffText ? selectedDiffText.split("\n") : [];

  return (
    <div className="git-graph-view">
      <div className="git-graph-scroll">
        <section className="git-graph-filters" aria-label="Graph filters">
          <div className="git-graph-filter-row">
            <label className="git-filter-field">
              <span className="git-filter-label">Branch / ref</span>
              <select
                className="select-input git-filter-select"
                value={refFilter}
                disabled={loading}
                onChange={(e) => setRefFilter(e.target.value)}
              >
                <option value="">All refs</option>
                {branchGroups.local.length > 0 && (
                  <optgroup label="Local branches">
                    {branchGroups.local.map((branch) => (
                      <option key={branch.name} value={branch.name}>
                        {branch.name}
                      </option>
                    ))}
                  </optgroup>
                )}
                {branchGroups.remote.length > 0 && (
                  <optgroup label="Remote branches">
                    {branchGroups.remote.map((branch) => (
                      <option key={branch.name} value={branch.name}>
                        {branch.name}
                      </option>
                    ))}
                  </optgroup>
                )}
              </select>
            </label>
            <form className="git-graph-search" onSubmit={handleSearchSubmit}>
              <label className="git-filter-field">
                <span className="git-filter-label">Search commits</span>
                <input
                  type="search"
                  className="text-input git-filter-input"
                  placeholder="Subject, author, SHA..."
                  value={searchInput}
                  disabled={loading}
                  onChange={(e) => setSearchInput(e.target.value)}
                />
              </label>
              <button
                type="submit"
                className="btn btn--sm"
                disabled={loading}
              >
                Search
              </button>
            </form>
          </div>
          {(activeFilters || searchInput) && (
            <div className="git-graph-filter-actions">
              <span className="git-muted-small">
                {activeFilters
                  ? "Filters are active. Pagination starts from the newest match."
                  : "Press Search to filter the commit graph."}
              </span>
              <button
                type="button"
                className="ghost-btn small"
                disabled={loading}
                onClick={handleClearFilters}
              >
                Clear filters
              </button>
            </div>
          )}
        </section>

        {error && rows.length > 0 && (
          <div className="banner banner--error git-changes-banner">
            <span>{error}</span>
            <button
              type="button"
              className="banner-dismiss"
              aria-label="Dismiss graph error"
              onClick={() => setError(null)}
            >
              ×
            </button>
          </div>
        )}

        {loading && rows.length === 0 ? (
          <div className="empty-state git-graph-empty">
            <p className="empty-state-title">Loading commit graph...</p>
          </div>
        ) : !loading && error && rows.length === 0 ? (
          <div className="empty-state git-graph-empty">
            <p className="empty-state-title">Unable to load commit graph</p>
            <p className="empty-state-desc">{error}</p>
            <button
              type="button"
              className="btn btn--sm"
              onClick={() => void fetchFirstPage()}
            >
              Retry
            </button>
          </div>
        ) : rows.length === 0 ? (
          <div className="empty-state git-graph-empty">
            <p className="empty-state-title">
              {activeFilters
                ? "No commits match the active filters"
                : "No commits yet"}
            </p>
            <p className="empty-state-desc">
              {activeFilters
                ? "Try clearing the branch or search filter."
                : "Create a commit in this repository to populate the graph."}
            </p>
          </div>
        ) : (
          <section className="git-graph-list" aria-label="Commit graph">
            {rows.map((row, idx) => {
              const geometry = buildGraphRowGeometry(
                row,
                incoming[idx] ?? [],
                GRAPH_ROW_HEIGHT
              );
              const isSelected = selectedSha === row.entry.sha;
              const relative = formatGitRelativeTime(row.entry.timestamp);
              return (
                <button
                  key={row.entry.sha}
                  type="button"
                  className={`git-graph-row${isSelected ? " is-selected" : ""}`}
                  aria-expanded={isSelected}
                  onClick={() => void handleSelectCommit(row)}
                >
                  <span
                    className="git-graph-lane"
                    style={{ width: `${laneCanvasWidth}px` }}
                    aria-hidden="true"
                  >
                    <svg
                      width={laneCanvasWidth}
                      height={GRAPH_ROW_HEIGHT}
                      viewBox={`0 0 ${laneCanvasWidth} ${GRAPH_ROW_HEIGHT}`}
                    >
                      {geometry.incomingLines.map((line, lineIdx) => (
                        <line
                          key={`in-${lineIdx}`}
                          x1={line.x}
                          y1={0}
                          x2={line.x}
                          y2={geometry.node.cy}
                          stroke={line.color}
                          strokeWidth={2}
                        />
                      ))}
                      {geometry.passThroughLines.map((line, lineIdx) => (
                        <line
                          key={`pass-${lineIdx}`}
                          x1={line.x}
                          y1={0}
                          x2={line.x}
                          y2={GRAPH_ROW_HEIGHT}
                          stroke={line.color}
                          strokeWidth={2}
                        />
                      ))}
                      {geometry.edgePaths.map((path, pathIdx) => (
                        <path
                          key={`edge-${pathIdx}`}
                          d={path.d}
                          fill="none"
                          stroke={path.color}
                          strokeWidth={path.isMerge ? 1.8 : 2}
                          strokeLinecap="round"
                        />
                      ))}
                      <circle
                        cx={geometry.node.cx}
                        cy={geometry.node.cy}
                        r={geometry.node.isMerge ? 4.5 : 3.5}
                        fill={geometry.node.color}
                        stroke={
                          isSelected
                            ? "var(--text-primary)"
                            : geometry.node.ring
                              ? "var(--bg-surface)"
                              : geometry.node.color
                        }
                        strokeWidth={geometry.node.ring ? 1.5 : 0}
                      />
                    </svg>
                  </span>
                  <span className="git-graph-row-content">
                    <span className="git-graph-subject">
                      {row.entry.subject || "(no subject)"}
                    </span>
                    <span className="git-graph-meta">
                      {row.entry.refs.length > 0 && (
                        <span className="git-graph-refs">
                          {row.entry.refs.map((badge, badgeIdx) => (
                            <RefBadge
                              key={`${badge.kind}-${badge.label}-${badgeIdx}`}
                              badge={badge}
                            />
                          ))}
                        </span>
                      )}
                      <span className="git-graph-sha">
                        {formatShortSha(row.entry.shortSha || row.entry.sha)}
                      </span>
                      <span className="git-graph-author">
                        {row.entry.author}
                      </span>
                      {relative && (
                        <span className="git-graph-time">{relative}</span>
                      )}
                    </span>
                  </span>
                </button>
              );
            })}
            {hasMore && (
              <div className="git-graph-load-more">
                <button
                  type="button"
                  className="btn btn--sm"
                  disabled={loadingMore || loading}
                  onClick={() => void handleLoadMore()}
                >
                  {loadingMore ? "Loading more..." : "Load more commits"}
                </button>
              </div>
            )}
          </section>
        )}
      </div>

      {selectedSha && (
        <div
          className="git-graph-drawer-backdrop"
          onClick={closeDrawer}
          role="presentation"
        >
          <aside
            className="git-graph-drawer"
            role="dialog"
            aria-modal="true"
            aria-label="Commit details"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="git-graph-drawer-head">
              <div className="git-graph-drawer-title-wrap">
                <span className="git-graph-drawer-eyebrow">Commit</span>
                <strong className="git-graph-drawer-title">
                  {commitSubject}
                </strong>
              </div>
              <button
                type="button"
                className="ghost-btn small"
                onClick={closeDrawer}
                aria-label="Close commit details"
              >
                ✕
              </button>
            </div>
            <div className="git-graph-drawer-body">
              <div className="git-commit-meta-card">
                <div className="git-commit-meta-row">
                  <span className="git-sha-pill">{commitSha}</span>
                  {commitParents.length > 0 && (
                    <span className="git-commit-parents">
                      parents: {formatShortParents(commitParents)}
                    </span>
                  )}
                  {commitParents.length === 0 && (
                    <span className="git-protected-pill">Root commit</span>
                  )}
                  {commitParents.length > 1 && (
                    <span className="git-protected-pill">Merge commit</span>
                  )}
                </div>
                <div className="git-commit-meta-line">
                  <span>{commitAuthor}</span>
                  {commitEmail && (
                    <span className="git-commit-email">
                      &lt;{commitEmail}&gt;
                    </span>
                  )}
                </div>
                <div className="git-commit-meta-line git-muted-small">
                  {commitDate && <span>{commitDate}</span>}
                  {commitTimestamp > 0 && (
                    <span>· {formatGitRelativeTime(commitTimestamp)}</span>
                  )}
                </div>
                {commitRefs.length > 0 && (
                  <div className="git-graph-refs">
                    {commitRefs.map((badge, badgeIdx) => (
                      <RefBadge
                        key={`drawer-${badge.kind}-${badge.label}-${badgeIdx}`}
                        badge={badge}
                      />
                    ))}
                  </div>
                )}
              </div>

              {diffState.loading && (
                <div className="git-commit-diff-notice">
                  Loading commit diff...
                </div>
              )}
              {diffState.error && (
                <div className="banner banner--error git-changes-banner">
                  <span>{diffState.error}</span>
                </div>
              )}
              {detail && (
                <>
                  <div className="git-commit-stats">
                    <span>
                      {detail.totalFiles} file
                      {detail.totalFiles === 1 ? "" : "s"}
                    </span>
                    <span className="stat-add">
                      +{detail.totalAdditions}
                    </span>
                    <span className="stat-del">
                      -{detail.totalDeletions}
                    </span>
                    {detail.isRoot && <span>root</span>}
                    {detail.isMerge && <span>merge</span>}
                  </div>
                  {detail.truncated && (
                    <div className="banner banner--warn git-changes-banner">
                      <span>
                        This commit diff was truncated because it exceeded the
                        maximum size.
                      </span>
                    </div>
                  )}
                  {detail.body.trim().length > 0 && (
                    <pre className="git-commit-body">{detail.body}</pre>
                  )}
                  {detail.files.length > 0 && (
                    <div className="git-commit-files">
                      <div className="git-commit-section-head">
                        Changed files
                        {selectedFile && (
                          <button
                            type="button"
                            className="ghost-btn small"
                            onClick={() => setSelectedFile(null)}
                          >
                            Show all
                          </button>
                        )}
                      </div>
                      {detail.files.map((file) => {
                        const active = selectedFile === file.path;
                        return (
                          <button
                            key={file.path}
                            type="button"
                            className={`git-commit-file${active ? " is-active" : ""}`}
                            onClick={() =>
                              setSelectedFile(active ? null : file.path)
                            }
                          >
                            <span
                              className={`diff-status-badge diff-status-badge--${file.status}`}
                            >
                              {changeStatusBadge(file.status)}
                            </span>
                            <span className="git-commit-file-path">
                              {file.oldPath
                                ? `${file.oldPath} → ${file.path}`
                                : file.path}
                            </span>
                            <span className="git-commit-file-stats">
                              {file.isBinary ? (
                                <span>BIN</span>
                              ) : (
                                <>
                                  {file.additions > 0 && (
                                    <span className="stat-add">
                                      +{file.additions}
                                    </span>
                                  )}
                                  {file.deletions > 0 && (
                                    <span className="stat-del">
                                      -{file.deletions}
                                    </span>
                                  )}
                                </>
                              )}
                            </span>
                          </button>
                        );
                      })}
                    </div>
                  )}
                  <div className="git-commit-diff-wrap">
                    {selectedFile && diffLines.length === 0 ? (
                      <div className="git-commit-diff-notice">
                        This file&apos;s diff is not included (the diff may be
                        binary or truncated).
                      </div>
                    ) : diffLines.length === 0 ? (
                      <div className="git-commit-diff-notice">
                        No diff content available for this commit.
                      </div>
                    ) : (
                      <pre className="git-commit-diff">
                        {diffLines.map((line, lineIdx) => (
                          <span
                            key={lineIdx}
                            className={`git-diff-line git-diff-line--${classifyDiffLine(line)}`}
                          >
                            {line || " "}
                          </span>
                        ))}
                      </pre>
                    )}
                  </div>
                </>
              )}
            </div>
          </aside>
        </div>
      )}
    </div>
  );
}
