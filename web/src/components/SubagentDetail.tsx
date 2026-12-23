import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  ApiError,
  decidePermission,
  formatApiError,
  getSubagentMessages,
  sendSessionPrompt,
  stopSubagent,
} from "../api";
import { shouldAutoLoadOlder } from "../lib/chatStream";
import {
  formatJsonPretty,
  formatTime,
  mergeMessages,
  mergeTailMessages,
} from "../lib/format";
import {
  agentDisplayName,
  formatModelShortLabel,
} from "../lib/agents";
import {
  extractQuestionsFromMessage,
  extractQuestionsFromPermission,
  type QuestionWizardDraft,
} from "../lib/questions";
import {
  computeLastMessageSignature,
  effectiveSubagentStatus,
  shouldAutoScrollSubagentDetail,
  subagentDisplayName,
  type SubagentScrollSnapshot,
} from "../lib/subagents";
import {
  isSubagentActive,
  sessionDisplayTitle,
  type AskQuestionAnswer,
  type ChatMessage,
  type PendingPermissionInfo,
  type Session,
  type SubagentInfo,
} from "../types";
import { CodingAgentIcon } from "./CodingAgentIcon";
import { CollapsibleBlock } from "./CollapsibleBlock";
import { MarkdownContent } from "./MarkdownContent";
import { MarkdownFileChips } from "./MarkdownFileChips";
import { MarkdownPanel } from "./MarkdownPanel";
import { MessageQuestionsList } from "./MessageQuestionsList";
import { extractMarkdownToolFiles } from "../lib/markdownFiles";
import { PermissionCard } from "./PermissionCard";
import { QuestionWizardCard } from "./QuestionWizardCard";
import { StatusSpinner } from "./StatusSpinner";
import { ToolGroup } from "./ToolGroup";
import { buildChatStreamItems, shouldRenderMessageContent } from "../lib/chatStream";
import { VoiceStatusStrip } from "./VoiceStatusStrip";
import { useVoiceRuntime } from "../lib/useVoiceRuntime";
import { dispatchVoiceTranscript } from "../lib/voiceDispatch";
import { sanitizeForSpeech } from "../lib/voiceSanitizer";
import { buildQuestionAnswers, formatAnswerSummary } from "../lib/questions";

interface SubagentDetailProps {
  parentSession: Session;
  subagentId: string;
  pendingPermissions: PendingPermissionInfo[];
  refreshSignal: number;
  onBackToParent: () => void;
  onSubagentStateChanged: () => Promise<void>;
}

export function SubagentDetail({
  parentSession,
  subagentId,
  pendingPermissions,
  refreshSignal,
  onBackToParent,
  onSubagentStateChanged,
}: SubagentDetailProps) {
  const [fetchedParent, setFetchedParent] = useState<Session | null>(null);
  const [openFile, setOpenFile] = useState<{
    path: string;
    line?: number | null;
    endLine?: number | null;
    seq: number;
  } | null>(null);

  const handleOpenSubagentFile = useCallback(
    (path: string, line?: number, endLine?: number) => {
      setOpenFile((prev) => ({
        path,
        line: line ?? null,
        endLine: endLine ?? null,
        seq: (prev?.seq ?? 0) + 1,
      }));
    },
    []
  );
  const [fetchedSubagent, setFetchedSubagent] = useState<SubagentInfo | null>(
    null
  );
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const [hasMore, setHasMore] = useState(false);
  const [nextBeforeStep, setNextBeforeStep] = useState<number | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [notFound, setNotFound] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [stopWarning, setStopWarning] = useState<string | null>(null);
  const [stopping, setStopping] = useState(false);
  const [decidingPermIds, setDecidingPermIds] = useState<
    Record<string, boolean>
  >({});
  const [questionDrafts, setQuestionDrafts] = useState<
    Record<string, QuestionWizardDraft>
  >({});
  const voice = useVoiceRuntime();
  const subPermsRef = useRef<PendingPermissionInfo[]>([]);
  const questionDraftsRef = useRef<Record<string, QuestionWizardDraft>>({});
  const handleDecidePermRef = useRef<
    (permId: string, allow: boolean, opts?: { reason?: string; answers?: AskQuestionAnswer[] }) => Promise<void>
  >(async () => {});
  questionDraftsRef.current = questionDrafts;

  const loadGenRef = useRef(0);
  const chatEndRef = useRef<HTMLDivElement | null>(null);
  const chatScrollRef = useRef<HTMLDivElement | null>(null);
  const loadOlderSentinelRef = useRef<HTMLDivElement | null>(null);
  const prependScrollAnchorRef = useRef<{
    scrollHeight: number;
    scrollTop: number;
  } | null>(null);
  const loadingOlderRef = useRef(false);
  const loadOlderCooldownRef = useRef(0);
  const loadOlderBlockedByErrorRef = useRef(false);
  const prevRefreshSignalRef = useRef(refreshSignal);
  const prevScrollSnapshotRef = useRef<SubagentScrollSnapshot>({
    sig: "empty",
    permCount: 0,
  });
  const messagesStateRef = useRef<{
    messages: ChatMessage[];
    hasMore: boolean;
    nextBeforeStep: number | null;
  }>({ messages: [], hasMore: false, nextBeforeStep: null });
  messagesStateRef.current = { messages, hasMore, nextBeforeStep };

  const parentSubagentSnapshot = useMemo(
    () =>
      parentSession.subagents?.find((sub) => sub.id === subagentId) ?? null,
    [parentSession.subagents, subagentId]
  );

  const subagentPermissions = useMemo(
    () =>
      pendingPermissions.filter(
        (perm) => perm.sessionId.trim() === subagentId.trim()
      ),
    [pendingPermissions, subagentId]
  );

  const activeSubagent = useMemo<SubagentInfo | null>(
    () => fetchedSubagent ?? parentSubagentSnapshot,
    [fetchedSubagent, parentSubagentSnapshot]
  );

  const loadLatest = useCallback(
    async (silent: boolean) => {
      const gen = ++loadGenRef.current;
      if (!silent) {
        setLoading(true);
        setError(null);
      }
      try {
        const res = await getSubagentMessages(parentSession.id, subagentId, {
          limit: 30,
        });
        if (gen !== loadGenRef.current) return;

        setFetchedParent(res.parentSession);
        setFetchedSubagent(res.subagent);
        setNotFound(false);
        setError(null);

        if (silent) {
          const cur = messagesStateRef.current;
          const merged = mergeTailMessages(
            cur.messages,
            cur.hasMore,
            cur.nextBeforeStep,
            res.messages,
            res.hasMore,
            res.nextBeforeStep
          );
          setMessages(merged.messages);
          setHasMore(merged.hasMore);
          setNextBeforeStep(merged.nextBeforeStep);
        } else {
          setMessages(res.messages);
          setHasMore(res.hasMore);
          setNextBeforeStep(res.nextBeforeStep);
        }
      } catch (err) {
        if (gen !== loadGenRef.current) return;
        const isNotFound =
          err instanceof ApiError &&
          (err.status === 404 || err.code === "subagent_not_found");
        if (isNotFound) {
          setNotFound(true);
          setError(formatApiError(err, "Không tìm thấy subagent này."));
        } else if (!silent || messagesStateRef.current.messages.length === 0) {
          setError(
            formatApiError(err, "Không thể tải tiến độ của subagent.")
          );
        }
      } finally {
        if (gen === loadGenRef.current) {
          setLoading(false);
        }
      }
    },
    [parentSession.id, subagentId]
  );

  useEffect(() => {
    prevRefreshSignalRef.current = refreshSignal;
    prevScrollSnapshotRef.current = { sig: "empty", permCount: 0 };
    setFetchedParent(null);
    setFetchedSubagent(null);
    setMessages([]);
    setHasMore(false);
    setNextBeforeStep(null);
    setNotFound(false);
    setError(null);
    setStopWarning(null);
    setStopping(false);
    void loadLatest(false);
    return () => {
      loadGenRef.current += 1;
    };
  }, [parentSession.id, subagentId, loadLatest]);

  useEffect(() => {
    if (prevRefreshSignalRef.current === refreshSignal) {
      return;
    }
    prevRefreshSignalRef.current = refreshSignal;
    void loadLatest(true);
  }, [refreshSignal, loadLatest]);

  useEffect(() => {
    const activeIds = new Set(subagentPermissions.map((p) => p.id));
    setQuestionDrafts((prev) => {
      const keys = Object.keys(prev);
      if (keys.every((id) => activeIds.has(id))) {
        return prev;
      }
      const next: Record<string, QuestionWizardDraft> = {};
      for (const id of keys) {
        if (activeIds.has(id)) {
          next[id] = prev[id];
        }
      }
      return next;
    });
  }, [subagentPermissions]);

  const lastMessageSignature = useMemo(
    () => computeLastMessageSignature(messages),
    [messages]
  );

  useEffect(() => {
    const prev = prevScrollSnapshotRef.current;
    const next: SubagentScrollSnapshot = {
      sig: lastMessageSignature,
      permCount: subagentPermissions.length,
    };
    prevScrollSnapshotRef.current = next;
    if (shouldAutoScrollSubagentDetail(prev, next)) {
      chatEndRef.current?.scrollIntoView({ behavior: "smooth", block: "end" });
    }
  }, [lastMessageSignature, subagentPermissions.length]);

  const handleLoadOlder = useCallback(async () => {
    if (!hasMore || nextBeforeStep === null || loadingOlderRef.current) return;
    const now = Date.now();
    if (now < loadOlderCooldownRef.current) return;
    const gen = loadGenRef.current;
    loadingOlderRef.current = true;
    loadOlderBlockedByErrorRef.current = false;
    setLoadingOlder(true);
    setError(null);
    try {
      const res = await getSubagentMessages(parentSession.id, subagentId, {
        limit: 30,
        beforeStep: nextBeforeStep,
      });
      if (gen !== loadGenRef.current) return;
      if (
        messagesStateRef.current.messages.length === 0 &&
        res.messages.length > 0
      ) {
        prevScrollSnapshotRef.current = {
          ...prevScrollSnapshotRef.current,
          sig: computeLastMessageSignature(res.messages),
        };
      }
      const el = chatScrollRef.current;
      if (el && messagesStateRef.current.messages.length > 0 && el.scrollHeight > el.clientHeight) {
        prependScrollAnchorRef.current = {
          scrollHeight: el.scrollHeight,
          scrollTop: el.scrollTop,
        };
      }
      setMessages((prev) => mergeMessages(res.messages, prev));
      setHasMore(res.hasMore);
      setNextBeforeStep(res.nextBeforeStep);
      loadOlderCooldownRef.current = Date.now() + 180;
    } catch (err) {
      if (gen !== loadGenRef.current) return;
      loadOlderBlockedByErrorRef.current = true;
      setError(formatApiError(err, "Không thể tải thêm tin nhắn cũ."));
    } finally {
      loadingOlderRef.current = false;
      if (gen === loadGenRef.current) {
        setLoadingOlder(false);
      }
    }
  }, [hasMore, nextBeforeStep, parentSession.id, subagentId]);

  useLayoutEffect(() => {
    const anchor = prependScrollAnchorRef.current;
    const el = chatScrollRef.current;
    if (!anchor || !el) return;
    const delta = el.scrollHeight - anchor.scrollHeight;
    if (delta > 0) {
      el.scrollTop = anchor.scrollTop + delta;
    }
    prependScrollAnchorRef.current = null;
  }, [messages]);

  useEffect(() => {
    loadOlderBlockedByErrorRef.current = false;
    loadOlderCooldownRef.current = 0;
    prependScrollAnchorRef.current = null;
    loadingOlderRef.current = false;
  }, [parentSession.id, subagentId]);

  useEffect(() => {
    if (!hasMore || nextBeforeStep === null || loading) return;
    const scroller = chatScrollRef.current;
    if (!scroller) return;

    const triggerIfNeeded = () => {
      if (loadingOlderRef.current || loadOlderBlockedByErrorRef.current) return;
      if (
        shouldAutoLoadOlder(
          scroller.scrollTop,
          scroller.scrollHeight,
          scroller.clientHeight,
          220
        )
      ) {
        void handleLoadOlder();
      }
    };

    scroller.addEventListener("scroll", triggerIfNeeded, { passive: true });

    let observer: IntersectionObserver | null = null;
    const sentinel = loadOlderSentinelRef.current;
    if (sentinel && typeof IntersectionObserver !== "undefined") {
      observer = new IntersectionObserver(
        (entries) => {
          if (entries.some((entry) => entry.isIntersecting)) {
            triggerIfNeeded();
          }
        },
        {
          root: scroller,
          rootMargin: "220px 0px 0px 0px",
          threshold: 0,
        }
      );
      observer.observe(sentinel);
    }

    return () => {
      scroller.removeEventListener("scroll", triggerIfNeeded);
      observer?.disconnect();
    };
  }, [hasMore, nextBeforeStep, loading, handleLoadOlder]);

  const handleStopSubagent = async () => {
    if (stopping || notFound) return;
    setStopping(true);
    setError(null);
    setStopWarning(null);
    try {
      const res = await stopSubagent(parentSession.id, subagentId);
      if (res.warning && res.warning.trim().length > 0) {
        setStopWarning(res.warning.trim());
      }
      setFetchedSubagent((prev) =>
        prev
          ? {
              ...prev,
              status: "idle",
              hasPendingPermission: false,
              activity: "",
              summary: "Đã dừng bởi người dùng",
            }
          : prev
      );
      await onSubagentStateChanged();
      await loadLatest(true);
    } catch (err) {
      setError(formatApiError(err, "Không thể dừng subagent."));
    } finally {
      setStopping(false);
    }
  };

  const handleDecidePermission = async (
    permId: string,
    allow: boolean,
    opts?: { reason?: string; answers?: AskQuestionAnswer[] }
  ) => {
    setDecidingPermIds((prev) => ({ ...prev, [permId]: true }));
    setError(null);
    try {
      await decidePermission(permId, allow, opts);
      await onSubagentStateChanged();
      await loadLatest(true);
    } catch (err) {
      setError(formatApiError(err, "Không thể gửi quyết định quyền."));
    } finally {
      setDecidingPermIds((prev) => {
        const next = { ...prev };
        delete next[permId];
        return next;
      });
    }
  };

  subPermsRef.current = subagentPermissions;
  handleDecidePermRef.current = handleDecidePermission;

  const dispatchVoiceTranscriptForSubagent = useCallback(
    (transcript: string) => {
      dispatchVoiceTranscript({
        transcript,
        voiceSettings: voice.voiceSettings,
        inlinePermissions: subPermsRef.current,
        questionDrafts: questionDraftsRef.current,
        isSubagentView: true,
        runtime: voice,
        decidePermission: (permId, allow) => {
          void handleDecidePermRef.current(permId, allow);
        },
        toggleQuestionOption: (permId, opt) => {
          const perm = subPermsRef.current.find((p) => p.id === permId);
          if (!perm) return;
          const qs = extractQuestionsFromPermission(perm);
          if (qs.length === 0) return;
          setQuestionDrafts((prev) => {
            const cur = prev[permId] ?? { stepIndex: 0, answers: {} };
            const stepIdx = Math.min(Math.max(0, cur.stepIndex ?? 0), qs.length - 1);
            const curStep = cur.answers[stepIdx] ?? { selectedOptions: [], customText: "" };
            const isMulti = qs[stepIdx].isMultiSelect;
            const prevSel = curStep.selectedOptions ?? [];
            const nextSel = isMulti
              ? prevSel.includes(opt)
                ? prevSel.filter((x) => x !== opt)
                : [...prevSel, opt]
              : prevSel.includes(opt)
                ? []
                : [opt];
            const nextDraft: QuestionWizardDraft = {
              ...cur,
              answers: { ...cur.answers, [stepIdx]: { ...curStep, selectedOptions: nextSel } },
            };
            questionDraftsRef.current = { ...questionDraftsRef.current, [permId]: nextDraft };
            return { ...prev, [permId]: nextDraft };
          });
        },
        setQuestionCustomText: (permId, text) => {
          const perm = subPermsRef.current.find((p) => p.id === permId);
          if (!perm) return;
          const qs = extractQuestionsFromPermission(perm);
          if (qs.length === 0) return;
          setQuestionDrafts((prev) => {
            const cur = prev[permId] ?? { stepIndex: 0, answers: {} };
            const stepIdx = Math.min(Math.max(0, cur.stepIndex ?? 0), qs.length - 1);
            const curStep = cur.answers[stepIdx] ?? { selectedOptions: [], customText: "" };
            const nextDraft: QuestionWizardDraft = {
              ...cur,
              answers: { ...cur.answers, [stepIdx]: { ...curStep, customText: text } },
            };
            questionDraftsRef.current = { ...questionDraftsRef.current, [permId]: nextDraft };
            return { ...prev, [permId]: nextDraft };
          });
        },
        stepQuestion: (permId, delta) => {
          const perm = subPermsRef.current.find((p) => p.id === permId);
          if (!perm) return;
          const qs = extractQuestionsFromPermission(perm);
          if (qs.length === 0) return;
          setQuestionDrafts((prev) => {
            const cur = prev[permId] ?? { stepIndex: 0, answers: {} };
            const nextStep = Math.min(
              Math.max(0, (cur.stepIndex ?? 0) + delta),
              qs.length - 1
            );
            if (nextStep !== (cur.stepIndex ?? 0)) {
              voice.speakPermissionStep(
                perm,
                nextStep,
                (fetchedParent ?? parentSession).projectName,
                true
              );
            }
            const nextDraft: QuestionWizardDraft = { ...cur, stepIndex: nextStep };
            questionDraftsRef.current = { ...questionDraftsRef.current, [permId]: nextDraft };
            return { ...prev, [permId]: nextDraft };
          });
        },
        submitQuestionAnswers: (permId) => {
          const perm = subPermsRef.current.find((p) => p.id === permId);
          if (!perm) return;
          const qs = extractQuestionsFromPermission(perm);
          if (qs.length === 0) return;
          const answers = buildQuestionAnswers(qs, questionDraftsRef.current[permId]);
          const reason = formatAnswerSummary(answers);
          void handleDecidePermRef.current(permId, true, {
            reason: reason.trim().length > 0 ? reason : undefined,
            answers,
          });
        },
      });
    },
    [fetchedParent, parentSession, voice]
  );

  useEffect(() => {
    const unregisterMsgs = voice.registerActiveMessagesProvider(
      () => messagesStateRef.current.messages
    );
    const unregisterAuto = voice.registerAutoListenHandler(
      dispatchVoiceTranscriptForSubagent,
      () => subPermsRef.current.length === 1
    );
    return () => {
      unregisterMsgs();
      unregisterAuto();
    };
  }, [dispatchVoiceTranscriptForSubagent, voice]);

  const subName = subagentDisplayName(subagentId, activeSubagent);
  const subRole = activeSubagent?.role?.trim() ?? "";
  const effectiveStatus =
    subagentPermissions.length > 0
      ? "waiting_permission"
      : effectiveSubagentStatus(activeSubagent);
  const canStop =
    !notFound &&
    (Boolean(activeSubagent && isSubagentActive(activeSubagent)) ||
      subagentPermissions.length > 0);
  const parentTitle = sessionDisplayTitle(fetchedParent ?? parentSession);

  return (
    <>
      <header className="detail-header subagent-header">
        <div className="detail-header-top">
          <button
            type="button"
            className="icon-btn"
            aria-label="Quay lại phiên cha"
            title="Quay lại phiên cha"
            onClick={onBackToParent}
          >
            ←
          </button>

          <div className="detail-title-group">
            <div className="subagent-detail-title-row">
              <span className="detail-title">{subName}</span>
              {subRole.length > 0 && (
                <span className="subagent-role-badge">{subRole}</span>
              )}
            </div>
            <span className="detail-subtitle">
              <span>Subagent</span>
              <span>·</span>
              <span>{parentTitle}</span>
            </span>
          </div>

          <button
            type="button"
            className="icon-btn"
            aria-label="Làm mới tiến độ subagent"
            title="Làm mới"
            disabled={loading}
            onClick={() => void loadLatest(false)}
          >
            ↻
          </button>
        </div>

        <div className="detail-header-bar subagent-header-bar">
          <StatusSpinner status={effectiveStatus} />

          <button
            type="button"
            className={`voice-header-btn ${voice.voiceSettings.enabled ? "is-active" : ""}`}
            aria-pressed={voice.voiceSettings.enabled}
            onClick={() => {
              const next = !voice.voiceSettings.enabled;
              if (next) voice.unlockAudio();
              voice.updateVoiceSettings({ enabled: next });
            }}
          >
            <span>{voice.voiceSettings.enabled ? "🔊 Voice: Bật" : "🔈 Voice"}</span>
          </button>
          <button
            type="button"
            className="voice-header-btn"
            aria-label="Cài đặt Voice"
            onClick={() => voice.setVoiceSettingsModalOpen(true)}
          >
            <span>⚙ Voice</span>
          </button>

          {canStop && (
            <button
              type="button"
              className="btn btn--danger subagent-header-stop-btn"
              disabled={stopping}
              onClick={() => void handleStopSubagent()}
              aria-label="Dừng Subagent"
            >
              {stopping ? "Đang dừng..." : "■ Dừng Subagent"}
            </button>
          )}
        </div>
      </header>

      {error && (
        <div className="banner banner--error" role="alert">
          <span>{error}</span>
          <button
            type="button"
            className="banner-dismiss"
            aria-label="Đóng thông báo lỗi"
            onClick={() => setError(null)}
          >
            ×
          </button>
        </div>
      )}

      {stopWarning && (
        <div className="banner banner--warn" role="status">
          <span>⚠ {stopWarning}</span>
          <button
            type="button"
            className="banner-dismiss"
            aria-label="Đóng cảnh báo"
            onClick={() => setStopWarning(null)}
          >
            ×
          </button>
        </div>
      )}

      <div className="chat-scroll" ref={chatScrollRef}>
        {hasMore && nextBeforeStep !== null && (
          <div className="load-more-wrap" ref={loadOlderSentinelRef}>
            {loadingOlder ? (
              <div className="load-more-indicator" role="status" aria-live="polite">
                <span className="status-spinner status-spinner-run status-spinner--sm" />
                <span>Đang tải tin nhắn cũ…</span>
              </div>
            ) : (
              <button
                type="button"
                className="btn btn--sm subagent-load-more-btn load-more-btn"
                onClick={() => void handleLoadOlder()}
              >
                Tải thêm tin nhắn cũ
              </button>
            )}
          </div>
        )}

        {loading && messages.length === 0 ? (
          <div className="empty-state">
            <p className="empty-state-title">Đang tải tiến độ subagent...</p>
          </div>
        ) : notFound ? (
          <div className="empty-state">
            <p className="empty-state-title">Không tìm thấy subagent</p>
            <p className="empty-state-desc">
              Subagent này không còn tồn tại hoặc không thuộc phiên cha đã chọn.
            </p>
            <button
              type="button"
              className="btn btn--primary"
              onClick={onBackToParent}
            >
              ← Về phiên cha
            </button>
          </div>
        ) : messages.length === 0 ? (
          <div className="empty-state">
            <p className="empty-state-title">Chưa có nhật ký hoạt động</p>
            <p className="empty-state-desc">
              Subagent chưa ghi nhận bước thực thi hoặc tin nhắn nào.
            </p>
          </div>
        ) : (
          buildChatStreamItems(messages, { isSubagentView: true }).map((streamItem) => {
            if (streamItem.type === "tool_group") {
              const mdFiles = extractMarkdownToolFiles(streamItem.steps);
              return (
                <div key={streamItem.key} className="tool-group-with-chips">
                  <ToolGroup steps={streamItem.steps} />
                  {mdFiles.length > 0 && (
                    <MarkdownFileChips
                      files={mdFiles}
                      onOpenFile={(p) => handleOpenSubagentFile(p)}
                    />
                  )}
                </div>
              );
            }
            if (streamItem.type !== "message") {
              return null;
            }
            const msg = streamItem.message;
            const roleLower = msg.role.trim().toLowerCase();
            const isSystem = roleLower === "system";
            const isUser = roleLower === "user";
            const prettyToolArgs = formatJsonPretty(msg.toolArgs);
            const key = streamItem.key;

            if (isSystem) {
              return (
                <div
                  key={key}
                  className="subagent-task-card"
                  role="region"
                  aria-label="Nhiệm vụ được giao"
                >
                  <div className="subagent-task-header">
                    <div className="subagent-task-title-group">
                      <span className="subagent-task-title">
                        📋 Nhiệm vụ được giao
                      </span>
                      <span className="subagent-task-badge">
                        Nhiệm vụ hệ thống
                      </span>
                    </div>
                    {msg.createdAt > 0 && (
                      <span className="subagent-task-time">
                        {formatTime(msg.createdAt)}
                      </span>
                    )}
                  </div>
                  {msg.content.trim().length > 0 && (
                    <div className="subagent-task-body">
                      <MarkdownContent
                        content={msg.content}
                        onOpenFileLink={handleOpenSubagentFile}
                      />
                    </div>
                  )}
                </div>
              );
            }

            const showToolBlock = !isUser && msg.toolName.trim().length > 0;
            const messageQuestions = !isUser
              ? extractQuestionsFromMessage(msg)
              : null;
            const showMessageContent = shouldRenderMessageContent(
              msg,
              isUser,
              showToolBlock
            );
            const resolvedMsgAgent = !isUser
              ? msg.agentType || parentSession.agentType
              : undefined;
            const resolvedModelShort = formatModelShortLabel(msg.model);

            return (
              <div
                key={key}
                className={`msg-row ${
                  isUser ? "msg-row--user" : "msg-row--assistant"
                }`}
              >
                <div
                  className={`msg-bubble ${
                    isUser ? "msg-bubble--user" : "msg-bubble--assistant"
                  }`}
                >
                  {!isUser && resolvedMsgAgent && (
                    <div className="msg-assistant-header">
                      <span className="msg-assistant-dot" aria-hidden="true" />
                      <CodingAgentIcon agentType={resolvedMsgAgent} size={13} />
                      <span className="msg-model-label">
                        {resolvedModelShort || agentDisplayName(resolvedMsgAgent)}
                      </span>
                    </div>
                  )}

                  {!isUser && msg.thinking.trim().length > 0 && (
                    <CollapsibleBlock
                      label="💭 Suy nghĩ"
                      content={msg.thinking}
                    />
                  )}

                  {showToolBlock && (
                    <CollapsibleBlock
                      label={`🛠 Tool: ${msg.toolName}`}
                      content={
                        prettyToolArgs ||
                        msg.toolArgs ||
                        msg.content.trim() ||
                        "(không có tham số)"
                      }
                    />
                  )}

                  {messageQuestions && messageQuestions.length > 0 ? (
                    <MessageQuestionsList questions={messageQuestions} />
                  ) : (
                    showMessageContent &&
                    (isUser ? (
                      <MarkdownContent
                        content={msg.content}
                        preserveLineBreaks
                        highlightSkills
                        highlightAgentMentions
                        onOpenFileLink={handleOpenSubagentFile}
                      />
                    ) : (
                      <MarkdownContent
                        content={msg.content}
                        onOpenFileLink={handleOpenSubagentFile}
                      />
                    ))
                  )}

                  {msg.attachments.length > 0 && (
                    <div
                      className="msg-meta"
                      style={{ marginTop: 6, padding: 0 }}
                    >
                      {msg.attachments.map((att) =>
                        !att.isImage && att.kind === "workspace" && att.relPath ? (
                          <button
                            key={att.id || att.name}
                            type="button"
                            className="project-tag msg-attachment-chip--clickable"
                            onClick={() => handleOpenSubagentFile(att.relPath!)}
                          >
                            📄 {att.name}
                          </button>
                        ) : (
                          <span key={att.id || att.name} className="project-tag">
                            📎 {att.name}
                          </span>
                        )
                      )}
                    </div>
                  )}
                </div>

                {(resolvedModelShort ||
                  msg.createdAt > 0 ||
                  (!isUser &&
                    voice.voiceSettings.enabled &&
                    voice.capabilities.ttsSupported &&
                    sanitizeForSpeech(msg.content, { lang: voice.voiceSettings.lang }).length >
                      0)) && (
                  <div className="msg-meta">
                    {!isUser && resolvedModelShort && <span>{resolvedModelShort}</span>}
                    {msg.createdAt > 0 && (
                      <span>{formatTime(msg.createdAt)}</span>
                    )}
                    {!isUser &&
                      voice.voiceSettings.enabled &&
                      voice.capabilities.ttsSupported &&
                      sanitizeForSpeech(msg.content, { lang: voice.voiceSettings.lang }).length >
                        0 && (
                        <button
                          type="button"
                          className={`voice-msg-speak-btn ${
                            voice.speaking && voice.speakingMessageId === key ? "is-speaking" : ""
                          }`}
                          aria-label={
                            voice.speaking && voice.speakingMessageId === key
                              ? "Dừng đọc tin nhắn"
                              : "Đọc tin nhắn"
                          }
                          onClick={() => {
                            if (voice.speaking && voice.speakingMessageId === key) {
                              voice.stopSpeaking();
                            } else {
                              voice.speakMessage({ id: key, content: msg.content });
                            }
                          }}
                        >
                          {voice.speaking && voice.speakingMessageId === key ? "⏹ Dừng" : "🔊 Đọc"}
                        </button>
                      )}
                  </div>
                )}
              </div>
            );
          })
        )}

        {subagentPermissions.map((perm) => {
          const questions = extractQuestionsFromPermission(perm);
          const busy = Boolean(decidingPermIds[perm.id]);
          if (questions.length > 0) {
            return (
              <QuestionWizardCard
                key={perm.id}
                perm={perm}
                questions={questions}
                draft={questionDrafts[perm.id]}
                busy={busy}
                currentSubagentId={subagentId}
                onDraftChange={(updater) => {
                  setQuestionDrafts((prev) => {
                    const current = prev[perm.id] ?? {
                      stepIndex: 0,
                      answers: {},
                    };
                    const updated = updater(current);
                    if (updated.stepIndex !== current.stepIndex) {
                      voice.speakPermissionStep(
                        perm,
                        updated.stepIndex,
                        (fetchedParent ?? parentSession).projectName,
                        true
                      );
                    }
                    return {
                      ...prev,
                      [perm.id]: updated,
                    };
                  });
                }}
                onSubmit={(permId, answers, reason) =>
                  void handleDecidePermission(permId, true, {
                    reason: reason.trim().length > 0 ? reason : undefined,
                    answers,
                  })
                }
                onSkip={(permId) => void handleDecidePermission(permId, false)}
              />
            );
          }
          return (
            <PermissionCard
              key={perm.id}
              perm={perm}
              busy={busy}
              currentSubagentId={subagentId}
              onDecide={(permId, allow) =>
                void handleDecidePermission(permId, allow)
              }
            />
          );
        })}

        <div ref={chatEndRef} />
      </div>

      {openFile && (
        <div className="session-right-split-pane">
          <MarkdownPanel
            sessionId={parentSession.id}
            initialPath={openFile.path}
            initialLine={openFile.line}
            initialEndLine={openFile.endLine}
            openSeq={openFile.seq}
            refreshSignal={refreshSignal}
            onSendPrompt={async (reviewPrompt) => {
              await sendSessionPrompt(parentSession.id, { prompt: reviewPrompt });
              setOpenFile(null);
            }}
            onClose={() => setOpenFile(null)}
          />
        </div>
      )}

      <VoiceStatusStrip embedded />
      <footer className="subagent-footer">
        <span className="subagent-footer-text">
          Đang xem tiến độ Subagent (chỉ đọc)
        </span>
        {voice.voiceSettings.enabled &&
          voice.capabilities.sttSupported &&
          subagentPermissions.length === 1 && (
            <button
              type="button"
              className={`voice-mic-btn ${voice.listening ? "is-listening" : ""}`}
              aria-label={voice.listening ? "Dừng nghe" : "Trả lời bằng giọng nói"}
              aria-pressed={voice.listening}
              onClick={() => {
                if (voice.listening) {
                  voice.stopListening();
                } else {
                  voice.startListening(dispatchVoiceTranscriptForSubagent);
                }
              }}
            >
              {voice.listening ? "⏹" : "🎤"}
            </button>
          )}
        <button
          type="button"
          className="btn subagent-footer-back-btn"
          onClick={onBackToParent}
        >
          ← Về phiên cha
        </button>
      </footer>
    </>
  );
}
