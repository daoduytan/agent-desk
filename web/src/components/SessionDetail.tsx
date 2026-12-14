import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  decidePermission,
  getSessionMessages,
  getSkills,
  sendSessionPrompt,
  setAutoApprove,
  stopSession,
} from "../api";
import {
  extractQuestionsFromPermission,
  type QuestionWizardDraft,
} from "../lib/questions";
import type {
  AgentModelInfo,
  AskQuestionAnswer,
  AutoApproveConfig,
  AutoApproveScope,
  ChatMessage,
  PendingPermissionInfo,
  ServerStreamingTurn,
  Session,
  SkillInfo,
} from "../types";
import { DiffPanel } from "./DiffPanel";
import { QuestionWizardCard } from "./QuestionWizardCard";

type DetailTab = "chat" | "diff";

interface SessionDetailProps {
  session: Session;
  pendingPermissions: PendingPermissionInfo[];
  streamingTurn: ServerStreamingTurn | null;
  availableModels: AgentModelInfo[];
  defaultModelId: string | null;
  sessionError: string | null;
  refreshSignal: number;
  autoApprove: AutoApproveConfig;
  onAutoApproveUpdated: (config: AutoApproveConfig) => void;
  onBack: () => void;
  onClearSessionError: () => void;
}

function formatTime(epochMs: number): string {
  if (!epochMs || epochMs <= 0) return "";
  return new Date(epochMs).toLocaleTimeString("vi-VN", {
    hour: "2-digit",
    minute: "2-digit",
  });
}

function formatJsonPretty(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed || trimmed === "{}") return "";
  try {
    return JSON.stringify(JSON.parse(trimmed), null, 2);
  } catch {
    return trimmed;
  }
}

function mergeMessages(older: ChatMessage[], current: ChatMessage[]): ChatMessage[] {
  const seen = new Set<string>();
  const out: ChatMessage[] = [];
  for (const msg of [...older, ...current]) {
    const key = msg.id || `${msg.stepIndex}:${msg.role}:${msg.createdAt}`;
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(msg);
  }
  return out;
}

function CollapsibleBlock({
  label,
  content,
  defaultOpen = false,
}: {
  label: string;
  content: string;
  defaultOpen?: boolean;
}) {
  const [open, setOpen] = useState(defaultOpen);
  if (!content.trim()) return null;

  return (
    <div className="collapsible-card">
      <button
        type="button"
        className="collapsible-toggle"
        onClick={() => setOpen((v) => !v)}
        aria-expanded={open}
      >
        <span>{label}</span>
        <span>{open ? "▴" : "▾"}</span>
      </button>
      {open && <div className="collapsible-body">{content}</div>}
    </div>
  );
}

function PermissionCard({
  perm,
  busy,
  onDecide,
}: {
  perm: PendingPermissionInfo;
  busy: boolean;
  onDecide: (permId: string, allow: boolean) => void;
}) {
  const prettyArgs = useMemo(() => formatJsonPretty(perm.argsJson), [perm.argsJson]);

  return (
    <div className="permission-card" role="region" aria-label="Yêu cầu phê duyệt">
      <div className="permission-header">
        <span className="permission-title">⚠ Cần phê duyệt</span>
        <span className="permission-tool">{perm.toolName}</span>
      </div>

      <div className="permission-summary">{perm.summary}</div>

      {prettyArgs && (
        <CollapsibleBlock label="Tham số chi tiết" content={prettyArgs} />
      )}

      <div className="permission-actions">
        <button
          type="button"
          className="btn btn--allow"
          disabled={busy}
          onClick={() => onDecide(perm.id, true)}
        >
          {busy ? "Đang gửi..." : "✓ Cho phép"}
        </button>
        <button
          type="button"
          className="btn btn--deny"
          disabled={busy}
          onClick={() => onDecide(perm.id, false)}
        >
          {busy ? "Đang gửi..." : "✕ Từ chối"}
        </button>
      </div>
    </div>
  );
}

export function SessionDetail({
  session,
  pendingPermissions,
  streamingTurn,
  availableModels,
  defaultModelId,
  sessionError,
  refreshSignal,
  autoApprove,
  onAutoApproveUpdated,
  onBack,
  onClearSessionError,
}: SessionDetailProps) {
  const [tab, setTab] = useState<DetailTab>("chat");
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const [hasMore, setHasMore] = useState(false);
  const [nextBeforeStep, setNextBeforeStep] = useState<number | null>(null);
  const [loadingMessages, setLoadingMessages] = useState(true);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [localError, setLocalError] = useState<string | null>(null);

  const [draft, setDraft] = useState("");
  const [selectedModel, setSelectedModel] = useState<string>("");
  const [sending, setSending] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [decidingPermIds, setDecidingPermIds] = useState<Record<string, boolean>>({});
  const [questionDrafts, setQuestionDrafts] = useState<
    Record<string, QuestionWizardDraft>
  >({});
  const [togglingAutoApprove, setTogglingAutoApprove] = useState(false);

  const [modelSheetOpen, setModelSheetOpen] = useState(false);
  const [skillSheetOpen, setSkillSheetOpen] = useState(false);
  const [skills, setSkills] = useState<SkillInfo[]>([]);
  const [loadingSkills, setLoadingSkills] = useState(false);
  const [skillsError, setSkillsError] = useState<string | null>(null);
  const [skillSearch, setSkillSearch] = useState("");

  const chatEndRef = useRef<HTMLDivElement | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const loadGenRef = useRef(0);

  const canSendPrompt =
    session.agentType === "antigravity" &&
    !session.isMultiAgent &&
    session.workspacePath.trim().length > 0;

  const isRunning = Boolean(streamingTurn) || session.status === "running";

  const loadLatestMessages = useCallback(async () => {
    const gen = ++loadGenRef.current;
    setLoadingMessages(true);
    try {
      const res = await getSessionMessages(session.id, { limit: 30 });
      if (gen !== loadGenRef.current) return;
      setMessages(res.messages);
      setHasMore(res.hasMore);
      setNextBeforeStep(res.nextBeforeStep);
    } catch (err) {
      if (gen !== loadGenRef.current) return;
      setLocalError(
        err instanceof Error ? err.message : "Không thể tải lịch sử tin nhắn."
      );
    } finally {
      if (gen === loadGenRef.current) {
        setLoadingMessages(false);
      }
    }
  }, [session.id]);

  useEffect(() => {
    setMessages([]);
    setHasMore(false);
    setNextBeforeStep(null);
    setLocalError(null);
    setTab("chat");
    setSelectedModel(session.model || "");
    void loadLatestMessages();
    return () => {
      loadGenRef.current += 1;
    };
  }, [session.id, loadLatestMessages]);

  useEffect(() => {
    if (refreshSignal > 0) {
      void loadLatestMessages();
    }
  }, [refreshSignal, loadLatestMessages]);

  useEffect(() => {
    if (tab !== "chat") return;
    chatEndRef.current?.scrollIntoView({ behavior: "smooth", block: "end" });
  }, [
    tab,
    messages.length,
    streamingTurn?.assistantText,
    streamingTurn?.thoughtText,
    pendingPermissions.length,
  ]);

  useEffect(() => {
    const activeIds = new Set(pendingPermissions.map((p) => p.id));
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
  }, [pendingPermissions]);

  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 140)}px`;
  }, [draft]);

  const handleLoadOlder = async () => {
    if (!hasMore || nextBeforeStep === null || loadingOlder) return;
    const gen = loadGenRef.current;
    setLoadingOlder(true);
    setLocalError(null);
    try {
      const res = await getSessionMessages(session.id, {
        limit: 30,
        beforeStep: nextBeforeStep,
      });
      if (gen !== loadGenRef.current) return;
      setMessages((prev) => mergeMessages(res.messages, prev));
      setHasMore(res.hasMore);
      setNextBeforeStep(res.nextBeforeStep);
    } catch (err) {
      if (gen !== loadGenRef.current) return;
      setLocalError(
        err instanceof Error ? err.message : "Không thể tải tin nhắn cũ."
      );
    } finally {
      if (gen === loadGenRef.current) {
        setLoadingOlder(false);
      }
    }
  };

  const handleSend = async () => {
    const prompt = draft.trim();
    if (!prompt || sending || !canSendPrompt) return;
    setSending(true);
    setLocalError(null);
    onClearSessionError();
    try {
      await sendSessionPrompt(session.id, {
        prompt,
        model: selectedModel || undefined,
      });
      setDraft("");
    } catch (err) {
      setLocalError(err instanceof Error ? err.message : "Gửi prompt thất bại.");
    } finally {
      setSending(false);
    }
  };

  const handleStop = async () => {
    if (stopping) return;
    setStopping(true);
    setLocalError(null);
    try {
      await stopSession(session.id);
    } catch (err) {
      setLocalError(err instanceof Error ? err.message : "Không thể dừng phiên.");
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
    setLocalError(null);
    try {
      await decidePermission(permId, allow, opts);
    } catch (err) {
      setLocalError(
        err instanceof Error ? err.message : "Không thể gửi quyết định quyền."
      );
    } finally {
      setDecidingPermIds((prev) => {
        const next = { ...prev };
        delete next[permId];
        return next;
      });
    }
  };

  const directSession = Boolean(autoApprove.sessions[session.id]);
  const projectKey = session.projectName.trim().toLowerCase();
  const inheritedSource: AutoApproveScope | null = directSession
    ? "session"
    : projectKey && autoApprove.projects[projectKey]
      ? "project"
      : autoApprove.global
        ? "global"
        : null;

  const autoApproveLabel = togglingAutoApprove
    ? "Đang đổi..."
    : directSession
      ? "Tự duyệt: Bật"
      : inheritedSource === "project"
        ? "Tự duyệt · Dự án"
        : inheritedSource === "global"
          ? "Tự duyệt · Toàn cục"
          : "Tự duyệt: Tắt";

  const handleToggleSessionAutoApprove = async () => {
    if (togglingAutoApprove) return;
    setTogglingAutoApprove(true);
    setLocalError(null);
    try {
      const res = await setAutoApprove("session", !directSession, session.id);
      onAutoApproveUpdated(res.autoApprove);
    } catch (err) {
      setLocalError(
        err instanceof Error ? err.message : "Không thể cập nhật Tự duyệt."
      );
    } finally {
      setTogglingAutoApprove(false);
    }
  };

  const openSkillPicker = async () => {
    setSkillSheetOpen(true);
    setSkillSearch("");
    setLoadingSkills(true);
    setSkillsError(null);
    try {
      const res = await getSkills(session.workspacePath);
      setSkills(res.skills);
    } catch (err) {
      setSkillsError(
        err instanceof Error ? err.message : "Không thể tải danh sách skill."
      );
    } finally {
      setLoadingSkills(false);
    }
  };

  const insertSkill = (skillName: string) => {
    const token = `/${skillName} `;
    setDraft((prev) => {
      if (!prev.trim()) return token;
      const sep = prev.endsWith(" ") || prev.endsWith("\n") ? "" : " ";
      return `${prev}${sep}${token}`;
    });
    setSkillSheetOpen(false);
    window.setTimeout(() => textareaRef.current?.focus(), 50);
  };

  const filteredSkills = useMemo(() => {
    const q = skillSearch.trim().toLowerCase();
    if (!q) return skills;
    return skills.filter(
      (s) =>
        s.name.toLowerCase().includes(q) ||
        s.description.toLowerCase().includes(q)
    );
  }, [skills, skillSearch]);

  const activeModelLabel = useMemo(() => {
    const effective = selectedModel || defaultModelId || "";
    if (!effective) return "Model: Mặc định";
    const found = availableModels.find((m) => m.id === effective);
    return found ? found.name : effective;
  }, [selectedModel, defaultModelId, availableModels]);

  const showStreamingUserPrompt = useMemo(() => {
    if (!streamingTurn || !streamingTurn.userPrompt.trim()) return false;
    const lastMsg = messages[messages.length - 1];
    if (!lastMsg) return true;
    return !(
      lastMsg.role === "user" &&
      lastMsg.content.trim() === streamingTurn.userPrompt.trim()
    );
  }, [streamingTurn, messages]);

  const headerTitle =
    session.title.trim() ||
    session.summary.trim() ||
    `Phiên ${session.id.slice(0, 8)}`;

  const disabledHint = useMemo(() => {
    if (session.agentType !== "antigravity") {
      return `Phiên ${session.agentType} chỉ xem lịch sử — hiện chỉ hỗ trợ gửi prompt cho Antigravity.`;
    }
    if (session.isMultiAgent) {
      return "Phiên multi-agent chỉ ở chế độ xem trên mobile.";
    }
    return "Phiên này không có đường dẫn workspace để gửi prompt.";
  }, [session.agentType, session.isMultiAgent]);

  return (
    <>
      <header className="detail-header">
        <div className="detail-header-top">
          <button
            type="button"
            className="icon-btn"
            aria-label="Quay lại danh sách"
            onClick={onBack}
          >
            ←
          </button>

          <div className="detail-title-group">
            <span className="detail-title">{headerTitle}</span>
            <span className="detail-subtitle">
              {session.projectName && <span>{session.projectName}</span>}
              {session.projectName && <span>·</span>}
              <span>
                {pendingPermissions.length > 0
                  ? "Cần duyệt"
                  : isRunning
                    ? "Đang chạy"
                    : session.status === "error"
                      ? "Lỗi"
                      : "Sẵn sàng"}
              </span>
            </span>
          </div>

          <div className="segmented" role="tablist" aria-label="Chế độ xem phiên">
            <button
              type="button"
              className={`segmented-btn ${
                tab === "chat" ? "segmented-btn--active" : ""
              }`}
              onClick={() => setTab("chat")}
            >
              Chat
            </button>
            <button
              type="button"
              className={`segmented-btn ${
                tab === "diff" ? "segmented-btn--active" : ""
              }`}
              onClick={() => setTab("diff")}
            >
              Diff
            </button>
          </div>
        </div>

        <div className="detail-header-bar">
          <button
            type="button"
            className={`auto-approve-pill ${
              directSession
                ? "auto-approve-pill--direct"
                : inheritedSource
                  ? "auto-approve-pill--inherited"
                  : ""
            }`}
            aria-pressed={directSession}
            disabled={togglingAutoApprove}
            onClick={() => void handleToggleSessionAutoApprove()}
          >
            <span className="auto-approve-dot" aria-hidden="true" />
            <span>{autoApproveLabel}</span>
          </button>
          {!directSession && inheritedSource && (
            <span className="detail-header-hint">
              Đang kế thừa · chạm để bật riêng cho phiên
            </span>
          )}
        </div>
      </header>

      {(localError || sessionError) && (
        <div className="banner banner--error">
          <span>{localError ?? sessionError}</span>
          <button
            type="button"
            className="banner-dismiss"
            aria-label="Đóng thông báo lỗi"
            onClick={() => {
              setLocalError(null);
              onClearSessionError();
            }}
          >
            ×
          </button>
        </div>
      )}

      {tab === "diff" ? (
        <DiffPanel sessionId={session.id} refreshSignal={refreshSignal} />
      ) : (
        <>
          <div className="chat-scroll">
            {hasMore && nextBeforeStep !== null && (
              <div className="load-more-wrap">
                <button
                  type="button"
                  className="btn btn--sm"
                  disabled={loadingOlder}
                  onClick={() => void handleLoadOlder()}
                >
                  {loadingOlder ? "Đang tải..." : "Tải thêm tin nhắn cũ"}
                </button>
              </div>
            )}

            {loadingMessages && messages.length === 0 && !streamingTurn ? (
              <div className="empty-state">
                <p className="empty-state-title">Đang tải cuộc hội thoại...</p>
              </div>
            ) : messages.length === 0 && !streamingTurn ? (
              <div className="empty-state">
                <p className="empty-state-title">Chưa có tin nhắn</p>
                <p className="empty-state-desc">
                  Gửi prompt bên dưới để tiếp tục trao đổi với agent.
                </p>
              </div>
            ) : (
              messages.map((msg, idx) => {
                const isUser = msg.role === "user";
                const prettyToolArgs = formatJsonPretty(msg.toolArgs);
                const key = msg.id || `${msg.stepIndex}-${idx}`;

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
                      {!isUser && msg.thinking.trim().length > 0 && (
                        <CollapsibleBlock
                          label="💭 Suy nghĩ"
                          content={msg.thinking}
                        />
                      )}

                      {!isUser && msg.toolName.trim().length > 0 && (
                        <CollapsibleBlock
                          label={`🛠 Tool: ${msg.toolName}`}
                          content={prettyToolArgs || msg.toolArgs || "(không có tham số)"}
                        />
                      )}

                      {msg.content.trim().length > 0 && (
                        <div>{msg.content}</div>
                      )}

                      {msg.attachments.length > 0 && (
                        <div className="msg-meta" style={{ marginTop: 6, padding: 0 }}>
                          {msg.attachments.map((att) => (
                            <span key={att.id || att.name} className="project-tag">
                              📎 {att.name}
                            </span>
                          ))}
                        </div>
                      )}
                    </div>

                    <div className="msg-meta">
                      {!isUser && msg.model && <span>{msg.model}</span>}
                      {msg.createdAt > 0 && <span>{formatTime(msg.createdAt)}</span>}
                    </div>
                  </div>
                );
              })
            )}

            {streamingTurn && (
              <>
                {showStreamingUserPrompt && (
                  <div className="msg-row msg-row--user">
                    <div className="msg-bubble msg-bubble--user">
                      {streamingTurn.userPrompt}
                    </div>
                  </div>
                )}

                <div className="msg-row msg-row--assistant">
                  <div className="msg-bubble msg-bubble--assistant msg-bubble--streaming">
                    <div className="streaming-header">
                      <span>Agent đang phản hồi</span>
                      <span className="streaming-dots">
                        <span />
                        <span />
                        <span />
                      </span>
                    </div>

                    {streamingTurn.thoughtText.trim().length > 0 && (
                      <CollapsibleBlock
                        label="💭 Đang suy nghĩ..."
                        content={streamingTurn.thoughtText}
                        defaultOpen={streamingTurn.assistantText.trim().length === 0}
                      />
                    )}

                    {streamingTurn.assistantText.trim().length > 0 && (
                      <div>{streamingTurn.assistantText}</div>
                    )}
                  </div>
                </div>
              </>
            )}

            {pendingPermissions.map((perm) => {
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
                    onDraftChange={(updater) => {
                      setQuestionDrafts((prev) => {
                        const current = prev[perm.id] ?? {
                          stepIndex: 0,
                          answers: {},
                        };
                        return {
                          ...prev,
                          [perm.id]: updater(current),
                        };
                      });
                    }}
                    onSubmit={(permId, answers, reason) =>
                      void handleDecidePermission(permId, true, {
                        reason: reason.trim().length > 0 ? reason : undefined,
                        answers,
                      })
                    }
                    onSkip={(permId) =>
                      void handleDecidePermission(permId, false)
                    }
                  />
                );
              }
              return (
                <PermissionCard
                  key={perm.id}
                  perm={perm}
                  busy={busy}
                  onDecide={(permId, allow) =>
                    void handleDecidePermission(permId, allow)
                  }
                />
              );
            })}

            <div ref={chatEndRef} />
          </div>

          <div className="composer">
            {!canSendPrompt ? (
              <div className="composer-hint">{disabledHint}</div>
            ) : (
              <>
                <div className="composer-toolbar">
                  <button
                    type="button"
                    className="composer-pill"
                    onClick={() => setModelSheetOpen(true)}
                  >
                    <span>🤖 {activeModelLabel}</span>
                  </button>
                  <button
                    type="button"
                    className="composer-pill"
                    onClick={() => void openSkillPicker()}
                  >
                    <span>/ Skill</span>
                  </button>
                </div>

                <div className="composer-row">
                  <textarea
                    ref={textareaRef}
                    rows={1}
                    className="composer-textarea"
                    placeholder="Nhập yêu cầu cho agent..."
                    value={draft}
                    onChange={(e) => setDraft(e.target.value)}
                    disabled={sending}
                  />

                  {isRunning ? (
                    <button
                      type="button"
                      className="btn btn--danger"
                      disabled={stopping}
                      onClick={() => void handleStop()}
                      aria-label="Dừng phiên"
                    >
                      {stopping ? "..." : "■ Dừng"}
                    </button>
                  ) : (
                    <button
                      type="button"
                      className="btn btn--primary"
                      disabled={sending || draft.trim().length === 0}
                      onClick={() => void handleSend()}
                      aria-label="Gửi prompt"
                    >
                      {sending ? "..." : "Gửi"}
                    </button>
                  )}
                </div>
              </>
            )}
          </div>
        </>
      )}

      {modelSheetOpen && (
        <div
          className="sheet-backdrop"
          onClick={(e) => {
            if (e.target === e.currentTarget) setModelSheetOpen(false);
          }}
        >
          <div className="sheet" role="dialog" aria-label="Chọn Model">
            <div className="sheet-handle" />
            <div className="sheet-header">
              <h3 className="sheet-title">Chọn Model</h3>
              <button
                type="button"
                className="icon-btn"
                aria-label="Đóng"
                onClick={() => setModelSheetOpen(false)}
              >
                ×
              </button>
            </div>
            <div className="sheet-body">
              <div className="option-list">
                <button
                  type="button"
                  className={`option-item ${
                    selectedModel === "" ? "option-item--selected" : ""
                  }`}
                  onClick={() => {
                    setSelectedModel("");
                    setModelSheetOpen(false);
                  }}
                >
                  <div className="option-main">
                    <span className="option-name">Mặc định máy chủ</span>
                    <span className="option-desc">
                      {defaultModelId ? `Hiện tại: ${defaultModelId}` : "Theo cấu hình ACP"}
                    </span>
                  </div>
                  {selectedModel === "" && <span>✓</span>}
                </button>

                {availableModels.map((model) => (
                  <button
                    key={model.id}
                    type="button"
                    className={`option-item ${
                      selectedModel === model.id ? "option-item--selected" : ""
                    }`}
                    onClick={() => {
                      setSelectedModel(model.id);
                      setModelSheetOpen(false);
                    }}
                  >
                    <div className="option-main">
                      <span className="option-name">{model.name}</span>
                      <span className="option-desc mono">
                        {model.id}
                        {model.isDefault ? " · mặc định" : ""}
                      </span>
                    </div>
                    {selectedModel === model.id && <span>✓</span>}
                  </button>
                ))}

                {availableModels.length === 0 && (
                  <p className="empty-state-desc" style={{ margin: "6px 2px" }}>
                    Danh sách model sẽ tự cập nhật sau khi ACP kết nối phiên đầu tiên.
                  </p>
                )}
              </div>
            </div>
          </div>
        </div>
      )}

      {skillSheetOpen && (
        <div
          className="sheet-backdrop"
          onClick={(e) => {
            if (e.target === e.currentTarget) setSkillSheetOpen(false);
          }}
        >
          <div className="sheet" role="dialog" aria-label="Chèn Skill">
            <div className="sheet-handle" />
            <div className="sheet-header">
              <h3 className="sheet-title">Chèn Skill (/)</h3>
              <button
                type="button"
                className="icon-btn"
                aria-label="Đóng"
                onClick={() => setSkillSheetOpen(false)}
              >
                ×
              </button>
            </div>
            <div className="sheet-body">
              <input
                type="search"
                className="text-input"
                placeholder="Tìm skill..."
                value={skillSearch}
                onChange={(e) => setSkillSearch(e.target.value)}
              />

              {loadingSkills && (
                <p className="empty-state-desc">Đang quét skill...</p>
              )}
              {skillsError && (
                <div className="banner banner--error" style={{ margin: 0 }}>
                  <span>{skillsError}</span>
                </div>
              )}

              {!loadingSkills && !skillsError && filteredSkills.length === 0 && (
                <p className="empty-state-desc">Không tìm thấy skill phù hợp.</p>
              )}

              <div className="option-list">
                {filteredSkills.map((skill) => (
                  <button
                    key={`${skill.source}:${skill.name}:${skill.path}`}
                    type="button"
                    className="option-item"
                    onClick={() => insertSkill(skill.name)}
                  >
                    <div className="option-main">
                      <span className="option-name mono">/{skill.name}</span>
                      {skill.description && (
                        <span className="option-desc">{skill.description}</span>
                      )}
                    </div>
                    <span className="project-tag">{skill.source}</span>
                  </button>
                ))}
              </div>
            </div>
          </div>
        </div>
      )}
    </>
  );
}
