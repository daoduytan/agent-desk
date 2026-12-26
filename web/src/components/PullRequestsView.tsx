import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  cherryPickPullRequest,
  commentPullRequest,
  formatApiError,
  getPullRequestDetail,
  getPullRequestFileDiff,
  listPullRequests,
  listRepoBranches,
  mergePullRequest,
  reviewPullRequest,
} from "../api";
import {
  canQuickMerge,
  ciStatusLabel,
  defaultMergeMethodsForProvider,
  formatShortTimestamp,
  isSafeExternalHttpUrl,
  mergeableLabel,
  prNumberPrefix,
  providerDisplayName,
} from "../lib/gitforge";
import type {
  GitAccountPublic,
  PullRequestDetail,
  PullRequestSummary,
  RepoBranch,
  SessionFileDiff,
  WatchedRepo,
} from "../types";

type PrStateTab = "open" | "merged" | "all";
type DetailTab = "overview" | "commits" | "files";

interface PullRequestsViewProps {
  accounts: GitAccountPublic[];
  watchedRepos: WatchedRepo[];
  selectedRepoId: string | null;
  selectedNumber: number | null;
  refreshSignal: number;
  onBackToInbox: () => void;
  onSelectPr: (repoId: string, number: number) => void;
  onBackToList: () => void;
  onOpenGitSettings: () => void;
  onStateChanged: () => Promise<void>;
}

const VISIBILITY_REFRESH_COOLDOWN_MS = 8000;

export function PullRequestsView({
  accounts,
  watchedRepos,
  selectedRepoId,
  selectedNumber,
  refreshSignal,
  onBackToInbox,
  onSelectPr,
  onBackToList,
  onOpenGitSettings,
  onStateChanged,
}: PullRequestsViewProps) {
  const [stateTab, setStateTab] = useState<PrStateTab>("open");
  const [repoFilter, setRepoFilter] = useState<string>("");
  const [prs, setPrs] = useState<PullRequestSummary[]>([]);
  const [listLoading, setListLoading] = useState(false);
  const [listError, setListError] = useState<string | null>(null);
  const [toast, setToast] = useState<string | null>(null);
  const [quickBusyKey, setQuickBusyKey] = useState<string | null>(null);
  const [approvedLocal, setApprovedLocal] = useState<Record<string, boolean>>({});

  // Detail state
  const [detail, setDetail] = useState<PullRequestDetail | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState<string | null>(null);
  const [detailTab, setDetailTab] = useState<DetailTab>("overview");
  const [expandedFile, setExpandedFile] = useState<string | null>(null);
  const [fileDiffs, setFileDiffs] = useState<Record<string, SessionFileDiff>>({});
  const [loadingFilePath, setLoadingFilePath] = useState<string | null>(null);
  const [commentBody, setCommentBody] = useState("");
  const [reviewAction, setReviewAction] = useState<"comment" | "request_changes">("comment");
  const [submittingAction, setSubmittingAction] = useState(false);

  // Merge modal state
  const [mergeTarget, setMergeTarget] = useState<{
    pr: PullRequestSummary;
    allowedMethods: string[];
    canDeleteBranch: boolean;
  } | null>(null);
  const [mergeMethod, setMergeMethod] = useState("merge");
  const [mergeDeleteBranch, setMergeDeleteBranch] = useState(true);
  const [mergeCommitMsg, setMergeCommitMsg] = useState("");
  const [mergeBusy, setMergeBusy] = useState(false);
  const [mergeError, setMergeError] = useState<string | null>(null);

  // Cherry-pick modal state (GitLab merged MRs)
  const [cherryPickTarget, setCherryPickTarget] = useState<PullRequestSummary | null>(null);
  const [branches, setBranches] = useState<RepoBranch[]>([]);
  const [branchesLoading, setBranchesLoading] = useState(false);
  const [branchSearch, setBranchSearch] = useState("");
  const [selectedBranch, setSelectedBranch] = useState("");
  const [createMr, setCreateMr] = useState(true);
  const [cherryPickBusy, setCherryPickBusy] = useState(false);
  const [cherryPickError, setCherryPickError] = useState<string | null>(null);

  const lastVisibleRefreshRef = useRef(0);
  const lastRefreshSignalRef = useRef(refreshSignal);

  const loadList = useCallback(
    async (refresh: boolean, silent = false) => {
      if (!silent) setListLoading(true);
      setListError(null);
      try {
        const items = await listPullRequests({
          repoId: repoFilter || undefined,
          state: stateTab,
          refresh,
        });
        setPrs(items);
      } catch (err) {
        setListError(formatApiError(err, "Không thể tải danh sách PR / MR."));
      } finally {
        if (!silent) setListLoading(false);
      }
    },
    [repoFilter, stateTab]
  );

  const loadDetail = useCallback(async (repoId: string, num: number) => {
    setDetailLoading(true);
    setDetailError(null);
    setExpandedFile(null);
    setFileDiffs({});
    try {
      const data = await getPullRequestDetail(repoId, num);
      setDetail(data);
    } catch (err) {
      setDetailError(formatApiError(err, "Không thể tải chi tiết PR / MR."));
    } finally {
      setDetailLoading(false);
    }
  }, []);

  // Load list on mount / tab switch / repo filter change (stale-while-revalidate).
  // When triggered by WS `gitForgeUpdated` (`refreshSignal`), read server cache (`refresh=false`)
  // instead of re-polling upstream to avoid a `refresh=true -> gitForgeUpdated -> refreshSignal++` loop.
  useEffect(() => {
    if (selectedRepoId && selectedNumber) return;
    const isSignalTriggered = refreshSignal !== lastRefreshSignalRef.current;
    lastRefreshSignalRef.current = refreshSignal;
    if (isSignalTriggered) {
      void loadList(false, true);
      return;
    }
    const hasExisting = prs.length > 0;
    void loadList(true, hasExisting);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [stateTab, repoFilter, selectedRepoId, selectedNumber, refreshSignal]);

  // Silent refresh on returning to tab with cooldown
  useEffect(() => {
    if (selectedRepoId && selectedNumber) return;
    const onVis = () => {
      if (document.visibilityState !== "visible") return;
      const now = Date.now();
      if (now - lastVisibleRefreshRef.current < VISIBILITY_REFRESH_COOLDOWN_MS) {
        return;
      }
      lastVisibleRefreshRef.current = now;
      void loadList(true, true);
    };
    document.addEventListener("visibilitychange", onVis);
    return () => document.removeEventListener("visibilitychange", onVis);
  }, [loadList, selectedRepoId, selectedNumber]);

  // Load detail when route points to a specific PR/MR
  useEffect(() => {
    if (selectedRepoId && selectedNumber) {
      setDetailTab("overview");
      setCommentBody("");
      void loadDetail(selectedRepoId, selectedNumber);
    } else {
      setDetail(null);
    }
  }, [selectedRepoId, selectedNumber, loadDetail]);

  const openMergeModal = (
    pr: PullRequestSummary,
    allowedMethods?: string[],
    canDeleteBranch?: boolean
  ) => {
    const methods =
      allowedMethods && allowedMethods.length > 0
        ? allowedMethods
        : defaultMergeMethodsForProvider(pr.provider);
    setMergeMethod(methods[0] ?? "merge");
    setMergeDeleteBranch(canDeleteBranch ?? true);
    setMergeCommitMsg("");
    setMergeError(null);
    setMergeTarget({
      pr,
      allowedMethods: methods,
      canDeleteBranch: canDeleteBranch ?? true,
    });
  };

  const openCherryPickModal = async (pr: PullRequestSummary) => {
    setCherryPickTarget(pr);
    setBranchSearch("");
    setSelectedBranch("");
    setCreateMr(true);
    setCherryPickError(null);
    setBranches([]);
    setBranchesLoading(true);
    try {
      const list = await listRepoBranches(pr.watchedRepoId);
      setBranches(list);
      const firstEligible = list.find((b) => b.name !== pr.targetBranch);
      if (firstEligible) setSelectedBranch(firstEligible.name);
    } catch (err) {
      setCherryPickError(formatApiError(err, "Không thể tải danh sách nhánh."));
    } finally {
      setBranchesLoading(false);
    }
  };

  const handleQuickApprove = async (pr: PullRequestSummary) => {
    const key = `${pr.watchedRepoId}#${pr.number}`;
    setQuickBusyKey(key);
    setListError(null);
    try {
      await reviewPullRequest(pr.watchedRepoId, pr.number, { action: "approve" });
      setApprovedLocal((prev) => ({ ...prev, [key]: true }));
      setToast(`Đã duyệt ${prNumberPrefix(pr.provider)}${pr.number}.`);
      if (detail && detail.watchedRepoId === pr.watchedRepoId && detail.number === pr.number) {
        await loadDetail(pr.watchedRepoId, pr.number);
      }
    } catch (err) {
      setListError(formatApiError(err, "Không thể duyệt PR / MR."));
    } finally {
      setQuickBusyKey(null);
    }
  };

  const handleConfirmMerge = async () => {
    if (!mergeTarget) return;
    setMergeBusy(true);
    setMergeError(null);
    const { pr } = mergeTarget;
    try {
      const res = await mergePullRequest(pr.watchedRepoId, pr.number, {
        method: mergeMethod,
        deleteBranch: mergeTarget.canDeleteBranch ? mergeDeleteBranch : false,
        commitMessage: mergeCommitMsg.trim() || undefined,
        headSha: pr.headSha || undefined,
      });
      setMergeTarget(null);
      setToast(
        res.warning
          ? `Đã merge ${prNumberPrefix(pr.provider)}${pr.number} (${res.warning})`
          : `Đã merge ${prNumberPrefix(pr.provider)}${pr.number}.`
      );
      await onStateChanged();
      if (selectedRepoId && selectedNumber) {
        await loadDetail(selectedRepoId, selectedNumber);
      } else {
        await loadList(true, false);
      }
    } catch (err) {
      setMergeError(formatApiError(err, "Merge thất bại."));
    } finally {
      setMergeBusy(false);
    }
  };

  const handleConfirmCherryPick = async () => {
    if (!cherryPickTarget || !selectedBranch) return;
    setCherryPickBusy(true);
    setCherryPickError(null);
    try {
      const res = await cherryPickPullRequest(
        cherryPickTarget.watchedRepoId,
        cherryPickTarget.number,
        {
          targetBranch: selectedBranch,
          createMergeRequest: createMr,
        }
      );
      setCherryPickTarget(null);
      setToast(
        res.mergeRequestNumber
          ? `Đã tạo Cherry-pick MR !${res.mergeRequestNumber} vào ${res.targetBranch}.`
          : `Đã cherry-pick vào nhánh ${res.targetBranch}.`
      );
      await onStateChanged();
      if (selectedRepoId && selectedNumber) {
        await loadDetail(selectedRepoId, selectedNumber);
      } else {
        await loadList(true, false);
      }
    } catch (err) {
      setCherryPickError(formatApiError(err, "Cherry-pick thất bại."));
    } finally {
      setCherryPickBusy(false);
    }
  };

  const handleSubmitCommentOrReview = async () => {
    if (!detail || !commentBody.trim()) return;
    setSubmittingAction(true);
    setDetailError(null);
    try {
      if (reviewAction === "request_changes") {
        await reviewPullRequest(detail.watchedRepoId, detail.number, {
          action: "request_changes",
          body: commentBody.trim(),
        });
        setToast("Đã gửi yêu cầu chỉnh sửa.");
      } else {
        await commentPullRequest(
          detail.watchedRepoId,
          detail.number,
          commentBody.trim()
        );
        setToast("Đã gửi bình luận.");
      }
      setCommentBody("");
      setReviewAction("comment");
      await loadDetail(detail.watchedRepoId, detail.number);
    } catch (err) {
      setDetailError(formatApiError(err, "Không thể gửi phản hồi."));
    } finally {
      setSubmittingAction(false);
    }
  };

  const handleToggleFile = async (path: string) => {
    if (expandedFile === path) {
      setExpandedFile(null);
      return;
    }
    setExpandedFile(path);
    if (!detail || fileDiffs[path]) return;
    setLoadingFilePath(path);
    try {
      const diff = await getPullRequestFileDiff(
        detail.watchedRepoId,
        detail.number,
        path
      );
      setFileDiffs((prev) => ({ ...prev, [path]: diff }));
    } catch (err) {
      setDetailError(formatApiError(err, `Không thể tải diff cho ${path}.`));
    } finally {
      setLoadingFilePath(null);
    }
  };

  const filteredBranches = useMemo(() => {
    const q = branchSearch.trim().toLowerCase();
    if (!q) return branches;
    return branches.filter((b) => b.name.toLowerCase().includes(q));
  }, [branches, branchSearch]);

  const renderPrCardActions = (pr: PullRequestSummary, compact = false) => {
    const isOpen = pr.state.toLowerCase() === "open";
    const isMergedGitlab =
      pr.provider === "gitlab" && pr.state.toLowerCase() === "merged";
    const key = `${pr.watchedRepoId}#${pr.number}`;
    const isBusy = quickBusyKey === key;
    const isApproved = Boolean(approvedLocal[key]);
    const mergeCheck = canQuickMerge(pr);

    return (
      <div className={`pr-card-actions${compact ? " compact" : ""}`}>
        {isOpen && (
          <>
            <button
              type="button"
              className={`ghost-btn small${isApproved ? " active" : ""}`}
              disabled={isBusy}
              onClick={(e) => {
                e.stopPropagation();
                void handleQuickApprove(pr);
              }}
            >
              {isBusy ? "..." : isApproved ? "Đã duyệt" : "Approve"}
            </button>
            <button
              type="button"
              className="primary-btn small"
              disabled={!mergeCheck.allowed}
              title={mergeCheck.reason ?? "Merge PR / MR"}
              onClick={(e) => {
                e.stopPropagation();
                openMergeModal(pr);
              }}
            >
              Merge
            </button>
          </>
        )}
        {isMergedGitlab && (
          <button
            type="button"
            className="ghost-btn small"
            onClick={(e) => {
              e.stopPropagation();
              void openCherryPickModal(pr);
            }}
          >
            Cherry-pick
          </button>
        )}
        {isSafeExternalHttpUrl(pr.webUrl) && (
          <a
            href={pr.webUrl}
            target="_blank"
            rel="noopener noreferrer"
            className="ghost-btn small"
            onClick={(e) => e.stopPropagation()}
          >
            Mở gốc
          </a>
        )}
      </div>
    );
  };

  return (
    <div className="pr-screen">
      {selectedRepoId && selectedNumber ? (
        <div className="pr-detail-shell">
          <header className="top-bar">
            <button type="button" className="ghost-btn" onClick={onBackToList}>
              ← Danh sách
            </button>
            <div className="top-bar-title">
              {detail
                ? `${prNumberPrefix(detail.provider)}${detail.number} · ${detail.repoFullName}`
                : `PR / MR #${selectedNumber}`}
            </div>
            <button
              type="button"
              className="ghost-btn"
              onClick={() => void loadDetail(selectedRepoId, selectedNumber)}
              disabled={detailLoading}
            >
              {detailLoading ? "..." : "Tải lại"}
            </button>
          </header>

          {toast && (
            <div className="pr-toast" onClick={() => setToast(null)}>
              {toast}
            </div>
          )}
          {detailError && <div className="error-banner">{detailError}</div>}

          {detailLoading && !detail ? (
            <div className="empty-state">Đang tải chi tiết PR / MR...</div>
          ) : detail ? (
            <div className="pr-detail-body">
              <div className="pr-detail-summary-card">
                <div className="pr-meta-row">
                  <span className={`git-provider-badge ${detail.provider}`}>
                    {providerDisplayName(detail.provider)}
                  </span>
                  <span className={`pr-state-pill ${detail.state.toLowerCase()}`}>
                    {detail.draft
                      ? "Draft"
                      : detail.state === "merged"
                        ? "Đã merge"
                        : detail.state === "closed"
                          ? "Đã đóng"
                          : "Đang mở"}
                  </span>
                  <span className="git-muted-small">{detail.repoFullName}</span>
                </div>
                <h2 className="pr-detail-title">
                  {detail.title}{" "}
                  <span className="git-muted">
                    {prNumberPrefix(detail.provider)}
                    {detail.number}
                  </span>
                </h2>
                <div className="pr-branch-line">
                  <code>{detail.sourceBranch}</code> → <code>{detail.targetBranch}</code>
                  <span className="git-muted-small">
                    · bởi @{detail.author} · {formatShortTimestamp(detail.updatedAt)}
                  </span>
                </div>

                <div className="pr-status-strip">
                  <span className="pr-stat-chip">
                    Duyệt: {detail.approvedCount}
                    {detail.approvedByMe ? " (Bạn đã duyệt)" : ""}
                  </span>
                  {ciStatusLabel(detail.ciStatus) && (
                    <span className={`pr-stat-chip ci-${detail.ciStatus}`}>
                      {ciStatusLabel(detail.ciStatus)}
                    </span>
                  )}
                  {mergeableLabel(detail.mergeable) && (
                    <span className={`pr-stat-chip merge-${detail.mergeable}`}>
                      {mergeableLabel(detail.mergeable)}
                    </span>
                  )}
                  <span className="pr-stat-chip">
                    +{detail.totalAdditions} / -{detail.totalDeletions} ({detail.totalFiles} tệp)
                  </span>
                </div>

                {detail.pipelineStages && detail.pipelineStages.length > 0 && (
                  <div className="pr-stages-row">
                    {detail.pipelineStages.map((st) => (
                      <span
                        key={st.stage}
                        className={`pr-stage-dot status-${st.status}`}
                        title={`${st.stage}: ${st.rawStatus || st.status}`}
                      >
                        {st.stage}
                      </span>
                    ))}
                  </div>
                )}

                <div className="pr-detail-actions">
                  {detail.state.toLowerCase() === "open" && (
                    <>
                      <button
                        type="button"
                        className="ghost-btn"
                        disabled={quickBusyKey !== null}
                        onClick={() => void handleQuickApprove(detail)}
                      >
                        {detail.approvedByMe ? "Đã Approve" : "Approve"}
                      </button>
                      <button
                        type="button"
                        className="primary-btn"
                        disabled={!canQuickMerge(detail).allowed}
                        title={canQuickMerge(detail).reason ?? "Merge"}
                        onClick={() =>
                          openMergeModal(
                            detail,
                            detail.allowedMergeMethods,
                            detail.canDeleteSourceBranch
                          )
                        }
                      >
                        Merge
                      </button>
                    </>
                  )}
                  {detail.provider === "gitlab" &&
                    detail.state.toLowerCase() === "merged" && (
                      <button
                        type="button"
                        className="primary-btn"
                        onClick={() => void openCherryPickModal(detail)}
                      >
                        Cherry-pick
                      </button>
                    )}
                  {isSafeExternalHttpUrl(detail.webUrl) && (
                    <a
                      href={detail.webUrl}
                      target="_blank"
                      rel="noopener noreferrer"
                      className="ghost-btn"
                    >
                      Mở trên {providerDisplayName(detail.provider)}
                    </a>
                  )}
                </div>
              </div>

              {(detail.parentPr ||
                (detail.cherryPicks && detail.cherryPicks.length > 0) ||
                (detail.siblingCherryPicks &&
                  detail.siblingCherryPicks.length > 0)) && (
                <div className="pr-lineage-card">
                  <div className="pr-lineage-title">Liên kết Cherry-pick</div>
                  {detail.parentPr && (
                    <button
                      type="button"
                      className="pr-lineage-row"
                      onClick={() =>
                        onSelectPr(
                          detail.parentPr!.watchedRepoId,
                          detail.parentPr!.number
                        )
                      }
                    >
                      <span className="git-muted-small">MR/PR gốc:</span>
                      <strong>
                        {prNumberPrefix(detail.parentPr.provider)}
                        {detail.parentPr.number} {detail.parentPr.title}
                      </strong>
                      <span className={`pr-state-pill ${detail.parentPr.state}`}>
                        {detail.parentPr.state}
                      </span>
                    </button>
                  )}
                  {(detail.cherryPicks ?? []).map((child) => (
                    <button
                      key={child.id}
                      type="button"
                      className="pr-lineage-row"
                      onClick={() => onSelectPr(child.watchedRepoId, child.number)}
                    >
                      <span className="git-muted-small">
                        → {child.targetBranch}
                      </span>
                      <strong>
                        {prNumberPrefix(child.provider)}
                        {child.number} {child.title}
                      </strong>
                      <span className={`pr-state-pill ${child.state}`}>
                        {child.state}
                      </span>
                    </button>
                  ))}
                  {(detail.siblingCherryPicks ?? []).map((sib) => (
                    <button
                      key={sib.id}
                      type="button"
                      className="pr-lineage-row"
                      onClick={() => onSelectPr(sib.watchedRepoId, sib.number)}
                    >
                      <span className="git-muted-small">
                        Cùng gốc → {sib.targetBranch}
                      </span>
                      <strong>
                        {prNumberPrefix(sib.provider)}
                        {sib.number} {sib.title}
                      </strong>
                      <span className={`pr-state-pill ${sib.state}`}>
                        {sib.state}
                      </span>
                    </button>
                  ))}
                </div>
              )}

              <div className="pr-detail-tabs">
                <button
                  type="button"
                  className={`chip-btn${detailTab === "overview" ? " active" : ""}`}
                  onClick={() => setDetailTab("overview")}
                >
                  Tổng quan &amp; Bình luận ({detail.comments.length})
                </button>
                <button
                  type="button"
                  className={`chip-btn${detailTab === "commits" ? " active" : ""}`}
                  onClick={() => setDetailTab("commits")}
                >
                  Commits ({detail.commits.length})
                </button>
                <button
                  type="button"
                  className={`chip-btn${detailTab === "files" ? " active" : ""}`}
                  onClick={() => setDetailTab("files")}
                >
                  Diff ({detail.files.length})
                </button>
              </div>

              {detailTab === "overview" && (
                <div className="pr-overview-panel">
                  {detail.body.trim() && (
                    <div className="pr-description-box">
                      <pre className="pr-pre-wrap">{detail.body}</pre>
                    </div>
                  )}

                  {detail.checks.length > 0 && (
                    <div className="pr-checks-box">
                      <div className="git-subblock-title">CI / Pipeline checks</div>
                      {detail.checks.map((chk, idx) => (
                        <div key={`${chk.name}-${idx}`} className="pr-check-row">
                          <span className={`pr-stage-dot status-${chk.status}`}>
                            {chk.status}
                          </span>
                          <span className="pr-check-name">
                            {chk.stage ? `${chk.stage} / ` : ""}
                            {chk.name}
                          </span>
                          {isSafeExternalHttpUrl(chk.webUrl) && (
                            <a
                              href={chk.webUrl}
                              target="_blank"
                              rel="noopener noreferrer"
                              className="git-muted-small"
                            >
                              Xem
                            </a>
                          )}
                        </div>
                      ))}
                    </div>
                  )}

                  <div className="pr-comments-list">
                    <div className="git-subblock-title">
                      Trao đổi ({detail.comments.length})
                    </div>
                    {detail.comments.length === 0 ? (
                      <div className="git-muted-small">Chưa có bình luận nào.</div>
                    ) : (
                      detail.comments.map((c) => (
                        <div key={c.id} className="pr-comment-card">
                          <div className="pr-comment-header">
                            <strong>@{c.author}</strong>
                            {c.kind === "approved" && (
                              <span className="pr-state-pill open">Approved</span>
                            )}
                            {c.kind === "changes_requested" && (
                              <span className="pr-state-pill closed">
                                Yêu cầu sửa
                              </span>
                            )}
                            <span className="git-muted-small">
                              {formatShortTimestamp(c.createdAt)}
                            </span>
                          </div>
                          {c.body && <pre className="pr-pre-wrap">{c.body}</pre>}
                        </div>
                      ))
                    )}
                  </div>

                  <div className="pr-comment-composer">
                    <div className="git-provider-toggle">
                      <button
                        type="button"
                        className={`chip-btn${reviewAction === "comment" ? " active" : ""}`}
                        onClick={() => setReviewAction("comment")}
                      >
                        Bình luận
                      </button>
                      <button
                        type="button"
                        className={`chip-btn${reviewAction === "request_changes" ? " active" : ""}`}
                        onClick={() => setReviewAction("request_changes")}
                      >
                        Yêu cầu chỉnh sửa
                      </button>
                    </div>
                    <textarea
                      className="text-input pr-textarea"
                      rows={3}
                      placeholder={
                        reviewAction === "request_changes"
                          ? "Nhập nội dung cần chỉnh sửa..."
                          : "Viết bình luận cho PR / MR..."
                      }
                      value={commentBody}
                      onChange={(e) => setCommentBody(e.target.value)}
                      disabled={submittingAction}
                    />
                    <button
                      type="button"
                      className="primary-btn"
                      disabled={submittingAction || !commentBody.trim()}
                      onClick={() => void handleSubmitCommentOrReview()}
                    >
                      {submittingAction
                        ? "Đang gửi..."
                        : reviewAction === "request_changes"
                          ? "Gửi yêu cầu sửa"
                          : "Gửi bình luận"}
                    </button>
                  </div>
                </div>
              )}

              {detailTab === "commits" && (
                <div className="pr-commits-list">
                  {detail.commits.length === 0 ? (
                    <div className="empty-state">Không có commit nào.</div>
                  ) : (
                    detail.commits.map((c) => (
                      <div key={c.sha} className="pr-commit-row">
                        <code className="pr-commit-sha">{c.shortSha}</code>
                        <div className="pr-commit-info">
                          <div className="pr-commit-msg">
                            {c.message.split("\n")[0]}
                          </div>
                          <div className="git-muted-small">
                            {c.authorName}
                            {c.authorUsername ? ` (@${c.authorUsername})` : ""} ·{" "}
                            {formatShortTimestamp(c.createdAt)}
                          </div>
                        </div>
                      </div>
                    ))
                  )}
                </div>
              )}

              {detailTab === "files" && (
                <div className="pr-files-list">
                  {detail.diffTruncated && (
                    <div className="settings-hint">
                      PR/MR có nhiều tệp thay đổi — chỉ hiển thị tối đa 500 tệp đầu tiên.
                    </div>
                  )}
                  {detail.files.length === 0 ? (
                    <div className="empty-state">Không có thay đổi tệp nào.</div>
                  ) : (
                    detail.files.map((file) => {
                      const isExpanded = expandedFile === file.path;
                      const loaded = fileDiffs[file.path];
                      return (
                        <div key={file.path} className="pr-diff-file-card">
                          <button
                            type="button"
                            className="pr-diff-file-header"
                            onClick={() => void handleToggleFile(file.path)}
                          >
                            <span className="pr-diff-file-path">
                              {isExpanded ? "▾ " : "▸ "}
                              {file.path}
                            </span>
                            <span className="pr-diff-stats">
                              <span className="diff-add">+{file.additions}</span>{" "}
                              <span className="diff-del">-{file.deletions}</span>
                            </span>
                          </button>
                          {isExpanded && (
                            <div className="pr-diff-file-body">
                              {loadingFilePath === file.path && !loaded ? (
                                <div className="git-muted-small">Đang tải diff...</div>
                              ) : loaded?.isBinary ? (
                                <div className="git-muted-small">Tệp nhị phân.</div>
                              ) : loaded && loaded.hunks.length > 0 ? (
                                loaded.hunks.map((hunk, hi) => (
                                  <div key={hi} className="diff-hunk">
                                    <div className="diff-hunk-header">{hunk.header}</div>
                                    {hunk.lines.map((line, li) => (
                                      <div
                                        key={li}
                                        className={`diff-line diff-line-${line.type}`}
                                      >
                                        <span className="diff-ln">
                                          {line.oldLine > 0 ? line.oldLine : ""}
                                        </span>
                                        <span className="diff-ln">
                                          {line.newLine > 0 ? line.newLine : ""}
                                        </span>
                                        <span className="diff-code">
                                          {line.type === "add"
                                            ? "+"
                                            : line.type === "del"
                                              ? "-"
                                              : " "}
                                          {line.content}
                                        </span>
                                      </div>
                                    ))}
                                  </div>
                                ))
                              ) : (
                                <div className="git-muted-small">
                                  Không có nội dung patch để hiển thị.
                                </div>
                              )}
                            </div>
                          )}
                        </div>
                      );
                    })
                  )}
                </div>
              )}
            </div>
          ) : null}
        </div>
      ) : (
        <div className="pr-list-shell">
          <header className="top-bar">
            <button type="button" className="ghost-btn" onClick={onBackToInbox}>
              ← Phiên
            </button>
            <div className="top-bar-title">GitHub &amp; GitLab PR / MR</div>
            <div className="top-bar-actions">
              <button
                type="button"
                className="ghost-btn small"
                onClick={() => void loadList(true, false)}
                disabled={listLoading}
              >
                {listLoading ? "..." : "Làm mới"}
              </button>
              <button
                type="button"
                className="ghost-btn small"
                onClick={onOpenGitSettings}
              >
                Tài khoản
              </button>
            </div>
          </header>

          {toast && (
            <div className="pr-toast" onClick={() => setToast(null)}>
              {toast}
            </div>
          )}
          {listError && <div className="error-banner">{listError}</div>}

          <div className="pr-toolbar">
            <div className="git-provider-toggle">
              <button
                type="button"
                className={`chip-btn${stateTab === "open" ? " active" : ""}`}
                onClick={() => setStateTab("open")}
              >
                Đang mở
              </button>
              <button
                type="button"
                className={`chip-btn${stateTab === "merged" ? " active" : ""}`}
                onClick={() => setStateTab("merged")}
              >
                Đã merge
              </button>
              <button
                type="button"
                className={`chip-btn${stateTab === "all" ? " active" : ""}`}
                onClick={() => setStateTab("all")}
              >
                Tất cả
              </button>
            </div>

            {watchedRepos.length > 0 && (
              <select
                className="select-input pr-repo-select"
                value={repoFilter}
                onChange={(e) => setRepoFilter(e.target.value)}
              >
                <option value="">Tất cả repo ({watchedRepos.length})</option>
                {watchedRepos.map((r) => (
                  <option key={r.id} value={r.id}>
                    {providerDisplayName(r.provider)} · {r.fullName}
                  </option>
                ))}
              </select>
            )}
          </div>

          {accounts.length === 0 || watchedRepos.length === 0 ? (
            <div className="empty-state pr-empty-setup">
              <p>
                {accounts.length === 0
                  ? "Chưa kết nối tài khoản GitHub hoặc GitLab nào."
                  : "Chưa chọn repository nào để theo dõi PR / MR."}
              </p>
              <button
                type="button"
                className="primary-btn"
                onClick={onOpenGitSettings}
              >
                Cấu hình Tài khoản &amp; Repo
              </button>
            </div>
          ) : listLoading && prs.length === 0 ? (
            <div className="empty-state">Đang tải danh sách PR / MR...</div>
          ) : prs.length === 0 ? (
            <div className="empty-state">
              Không có PR / MR nào khớp bộ lọc hiện tại.
            </div>
          ) : (
            <div className="pr-list">
              {prs.map((pr) => (
                <div
                  key={pr.id}
                  className={`pr-card${pr.isContextParent ? " context-parent" : ""}`}
                >
                  <div
                    className="pr-card-body"
                    role="button"
                    tabIndex={0}
                    onClick={() => onSelectPr(pr.watchedRepoId, pr.number)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter" || e.key === " ") {
                        e.preventDefault();
                        onSelectPr(pr.watchedRepoId, pr.number);
                      }
                    }}
                  >
                    <div className="pr-meta-row">
                      <span className={`git-provider-badge ${pr.provider}`}>
                        {providerDisplayName(pr.provider)}
                      </span>
                      <span className="git-muted-small">{pr.repoFullName}</span>
                      <span className="git-muted-small">
                        {prNumberPrefix(pr.provider)}
                        {pr.number}
                      </span>
                      {pr.draft && <span className="pr-state-pill closed">Draft</span>}
                      {pr.isContextParent && (
                        <span className="pr-state-pill merged">Gốc (Đã merge)</span>
                      )}
                      {ciStatusLabel(pr.ciStatus) && (
                        <span className={`pr-stat-chip ci-${pr.ciStatus}`}>
                          {ciStatusLabel(pr.ciStatus)}
                        </span>
                      )}
                    </div>
                    <div className="pr-card-title">{pr.title}</div>
                    <div className="pr-branch-line">
                      <code>{pr.sourceBranch}</code> → <code>{pr.targetBranch}</code>
                      <span className="git-muted-small">
                        · @{pr.author} · {formatShortTimestamp(pr.mergedAt ?? pr.updatedAt)}
                      </span>
                    </div>
                    {pr.pipelineStages && pr.pipelineStages.length > 0 && (
                      <div className="pr-stages-row">
                        {pr.pipelineStages.map((st) => (
                          <span
                            key={st.stage}
                            className={`pr-stage-dot status-${st.status}`}
                          >
                            {st.stage}
                          </span>
                        ))}
                      </div>
                    )}
                  </div>

                  {!pr.isContextParent && renderPrCardActions(pr)}

                  {pr.cherryPicks && pr.cherryPicks.length > 0 && (
                    <div className="pr-children-list">
                      {pr.cherryPicks.map((child) => (
                        <div key={child.id} className="pr-child-row">
                          <div
                            className="pr-child-main"
                            role="button"
                            tabIndex={0}
                            onClick={() =>
                              onSelectPr(child.watchedRepoId, child.number)
                            }
                            onKeyDown={(e) => {
                              if (e.key === "Enter" || e.key === " ") {
                                e.preventDefault();
                                onSelectPr(child.watchedRepoId, child.number);
                              }
                            }}
                          >
                            <span className="git-muted-small">↳</span>
                            <span className={`pr-state-pill ${child.state}`}>
                              {child.state}
                            </span>
                            <code>{child.targetBranch}</code>
                            <span className="pr-child-title">
                              {prNumberPrefix(child.provider)}
                              {child.number} {child.title}
                            </span>
                          </div>
                          {renderPrCardActions(child, true)}
                        </div>
                      ))}
                    </div>
                  )}
                </div>
              ))}
            </div>
          )}
        </div>
      )}

      {mergeTarget && (
        <div
          className="modal-backdrop"
          onClick={() => !mergeBusy && setMergeTarget(null)}
        >
          <div className="modal-card" onClick={(e) => e.stopPropagation()}>
            <div className="modal-header">
              <strong>
                Xác nhận Merge {prNumberPrefix(mergeTarget.pr.provider)}
                {mergeTarget.pr.number}
              </strong>
              <button
                type="button"
                className="ghost-btn small"
                disabled={mergeBusy}
                onClick={() => setMergeTarget(null)}
              >
                ✕
              </button>
            </div>
            <div className="modal-body">
              <div className="git-muted-small">{mergeTarget.pr.repoFullName}</div>
              <div>
                <strong>{mergeTarget.pr.title}</strong>
              </div>
              <div className="pr-branch-line">
                <code>{mergeTarget.pr.sourceBranch}</code> →{" "}
                <code>{mergeTarget.pr.targetBranch}</code>
              </div>
              {mergeTarget.pr.ciStatus === "failed" && (
                <div className="settings-error-banner">
                  Cảnh báo: CI / Pipeline hiện đang thất bại!
                </div>
              )}
              {mergeTarget.pr.ciStatus === "pending" && (
                <div className="settings-hint">
                  Lưu ý: CI / Pipeline vẫn đang chạy.
                </div>
              )}
              {mergeError && <div className="settings-error-banner">{mergeError}</div>}
              <label className="field-label">
                Kiểu merge
                <select
                  className="select-input"
                  value={mergeMethod}
                  onChange={(e) => setMergeMethod(e.target.value)}
                  disabled={mergeBusy}
                >
                  {mergeTarget.allowedMethods.map((m) => (
                    <option key={m} value={m}>
                      {m === "squash"
                        ? "Squash and merge"
                        : m === "rebase"
                          ? "Rebase and merge"
                          : "Create a merge commit"}
                    </option>
                  ))}
                </select>
              </label>
              {mergeTarget.canDeleteBranch && (
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={mergeDeleteBranch}
                    onChange={(e) => setMergeDeleteBranch(e.target.checked)}
                    disabled={mergeBusy}
                  />
                  <span>Xóa nhánh nguồn sau khi merge</span>
                </label>
              )}
              <input
                type="text"
                className="text-input"
                placeholder="Commit message tùy chọn..."
                value={mergeCommitMsg}
                onChange={(e) => setMergeCommitMsg(e.target.value)}
                disabled={mergeBusy}
              />
            </div>
            <div className="modal-footer">
              <button
                type="button"
                className="ghost-btn"
                disabled={mergeBusy}
                onClick={() => setMergeTarget(null)}
              >
                Hủy
              </button>
              <button
                type="button"
                className="primary-btn"
                disabled={mergeBusy}
                onClick={() => void handleConfirmMerge()}
              >
                {mergeBusy ? "Đang merge..." : "Xác nhận Merge"}
              </button>
            </div>
          </div>
        </div>
      )}

      {cherryPickTarget && (
        <div
          className="modal-backdrop"
          onClick={() => !cherryPickBusy && setCherryPickTarget(null)}
        >
          <div className="modal-card" onClick={(e) => e.stopPropagation()}>
            <div className="modal-header">
              <strong>Cherry-pick !{cherryPickTarget.number}</strong>
              <button
                type="button"
                className="ghost-btn small"
                disabled={cherryPickBusy}
                onClick={() => setCherryPickTarget(null)}
              >
                ✕
              </button>
            </div>
            <div className="modal-body">
              <div className="git-muted-small">{cherryPickTarget.repoFullName}</div>
              <div>
                <strong>{cherryPickTarget.title}</strong>
              </div>
              {cherryPickError && (
                <div className="settings-error-banner">{cherryPickError}</div>
              )}
              <input
                type="text"
                className="text-input"
                placeholder="Tìm nhánh đích..."
                value={branchSearch}
                onChange={(e) => setBranchSearch(e.target.value)}
                disabled={cherryPickBusy}
              />
              {branchesLoading ? (
                <div className="git-muted-small">Đang tải danh sách nhánh...</div>
              ) : (
                <div className="pr-branch-picker">
                  {filteredBranches.slice(0, 40).map((b) => {
                    const isSameTarget = b.name === cherryPickTarget.targetBranch;
                    return (
                      <button
                        key={b.name}
                        type="button"
                        className={`pr-branch-option${selectedBranch === b.name ? " active" : ""}`}
                        disabled={isSameTarget || cherryPickBusy}
                        onClick={() => setSelectedBranch(b.name)}
                      >
                        <span>{b.name}</span>
                        <span className="git-muted-small">
                          {isSameTarget
                            ? "Nhánh gốc"
                            : b.default
                              ? "default"
                              : b.protected
                                ? "protected"
                                : ""}
                        </span>
                      </button>
                    );
                  })}
                </div>
              )}
              <label className="checkbox-row">
                <input
                  type="checkbox"
                  checked={createMr}
                  onChange={(e) => setCreateMr(e.target.checked)}
                  disabled={cherryPickBusy}
                />
                <span>Tạo Merge Request mới với thay đổi này</span>
              </label>
            </div>
            <div className="modal-footer">
              <button
                type="button"
                className="ghost-btn"
                disabled={cherryPickBusy}
                onClick={() => setCherryPickTarget(null)}
              >
                Hủy
              </button>
              <button
                type="button"
                className="primary-btn"
                disabled={cherryPickBusy || !selectedBranch}
                onClick={() => void handleConfirmCherryPick()}
              >
                {cherryPickBusy ? "Đang xử lý..." : "Cherry-pick"}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
