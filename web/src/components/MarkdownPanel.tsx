import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  formatApiError,
  getSessionMarkdownFile,
  listSessionMarkdownFiles,
  MarkdownConflictError,
  openInEditor,
  saveSessionMarkdownFile,
} from "../api";
import { formatLanguageLabel, isMarkdownPath } from "../lib/markdownFiles";
import {
  formatMarkdownReviewPrompt,
  loadStoredMarkdownReviews,
  saveStoredMarkdownReviews,
  splitMarkdownBlocksWithLines,
  type MarkdownReviewComment,
} from "../lib/markdownReview";
import type {
  EditorsSnapshot,
  SessionMarkdownContentResponse,
  SessionMarkdownFile,
} from "../types";
import { CodeReadView } from "./CodeReadView";
import { MarkdownContent } from "./MarkdownContent";

export interface MarkdownPanelProps {
  sessionId: string;
  initialPath: string | null;
  initialLine?: number | null;
  initialEndLine?: number | null;
  openSeq: number;
  refreshSignal: number;
  editors?: EditorsSnapshot | null;
  onSendPrompt: (prompt: string) => Promise<void> | void;
  onClose: () => void;
  onStatusChange?: (info: { fileCount: number; hasDirtyOrComments: boolean }) => void;
}

export function MarkdownPanel({
  sessionId,
  initialPath,
  initialLine = null,
  initialEndLine = null,
  openSeq,
  refreshSignal,
  editors,
  onSendPrompt,
  onClose,
  onStatusChange,
}: MarkdownPanelProps) {
  const [files, setFiles] = useState<SessionMarkdownFile[]>([]);
  const [filesLoading, setFilesLoading] = useState(false);
  const [fileFilter, setFileFilter] = useState<"all" | "markdown" | "code">("all");
  const [showFileList, setShowFileList] = useState(!initialPath);

  const [activePath, setActivePath] = useState<string | null>(initialPath);
  const [activeLine, setActiveLine] = useState<number | null>(initialLine);
  const [activeEndLine, setActiveEndLine] = useState<number | null>(initialEndLine);
  const [jumpSeq, setJumpSeq] = useState(0);

  const [doc, setDoc] = useState<SessionMarkdownContentResponse | null>(null);
  const [docLoading, setDocLoading] = useState(false);
  const [docError, setDocError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const [mode, setMode] = useState<"read" | "edit">("read");
  const [editorText, setEditorText] = useState("");
  const [saving, setSaving] = useState(false);
  const [conflictDoc, setConflictDoc] = useState<SessionMarkdownContentResponse | null>(null);
  const [lastSavedAgentPath, setLastSavedAgentPath] = useState<string | null>(null);

  const [reviewsStore, setReviewsStore] = useState<
    Record<string, Record<string, MarkdownReviewComment[]>>
  >(() => loadStoredMarkdownReviews());
  const [mdCommentBlockId, setMdCommentBlockId] = useState<string | null>(null);
  const [mdCommentBody, setMdCommentBody] = useState("");
  const [editingCommentId, setEditingCommentId] = useState<string | null>(null);
  const [editingBody, setEditingBody] = useState("");
  const [trayExpanded, setTrayExpanded] = useState(false);
  const [overallNote, setOverallNote] = useState("");
  const [submittingReview, setSubmittingReview] = useState(false);

  const blockRefs = useRef<Map<string, HTMLDivElement>>(new Map());
  const isCodeDoc = Boolean(doc ? doc.readOnly || doc.kind === "code" : activePath && !isMarkdownPath(activePath));
  const isDirty = Boolean(!isCodeDoc && doc && mode === "edit" && editorText !== doc.content);
  const canOpenInEditor = Boolean(editors?.localSupported) && (editors?.editors.length ?? 0) > 0;

  const activeComments: MarkdownReviewComment[] = useMemo(() => {
    if (!activePath) return [];
    return reviewsStore[sessionId]?.[activePath] ?? [];
  }, [reviewsStore, sessionId, activePath]);

  const totalSessionComments = useMemo(() => {
    const byFile = reviewsStore[sessionId];
    if (!byFile) return 0;
    return Object.values(byFile).reduce((sum, arr) => sum + arr.length, 0);
  }, [reviewsStore, sessionId]);

  useEffect(() => {
    onStatusChange?.({
      fileCount: files.length,
      hasDirtyOrComments: isDirty || totalSessionComments > 0,
    });
  }, [files.length, isDirty, totalSessionComments, onStatusChange]);

  const loadFiles = useCallback(async (): Promise<SessionMarkdownFile[]> => {
    setFilesLoading(true);
    try {
      const resp = await listSessionMarkdownFiles(sessionId);
      setFiles(resp.files);
      return resp.files;
    } catch {
      return [];
    } finally {
      setFilesLoading(false);
    }
  }, [sessionId]);

  const loadDoc = useCallback(
    async (path: string, line?: number | null, endLine?: number | null) => {
      setActivePath(path);
      setActiveLine(line ?? null);
      setActiveEndLine(endLine ?? null);
      setJumpSeq((s) => s + 1);
      setShowFileList(false);
      setDocLoading(true);
      setDocError(null);
      setConflictDoc(null);
      setNotice(null);
      setMode("read");
      setMdCommentBlockId(null);
      setEditingCommentId(null);
      try {
        const loaded = await getSessionMarkdownFile(sessionId, path);
        if (loaded) {
          setDoc(loaded);
          setActivePath(loaded.path);
          setEditorText(loaded.content);
        }
      } catch (err) {
        setDoc(null);
        setDocError(formatApiError(err, "Unable to load file content."));
      } finally {
        setDocLoading(false);
      }
    },
    [sessionId]
  );

  // Sync external open trigger (file link click, Diff Open & review, ToolGroup chip, Files button)
  useEffect(() => {
    let cancelled = false;
    void (async () => {
      const list = await loadFiles();
      if (cancelled) return;
      if (initialPath) {
        await loadDoc(initialPath, initialLine, initialEndLine);
      } else if (!activePath) {
        const first = list.find((f) => f.exists);
        if (first) {
          await loadDoc(first.path, null, null);
        } else {
          setShowFileList(true);
        }
      }
    })();
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionId, initialPath, initialLine, initialEndLine, openSeq]);

  useEffect(() => {
    void loadFiles();
  }, [loadFiles, refreshSignal]);

  const blocks = useMemo(
    () => (isCodeDoc || !doc ? [] : splitMarkdownBlocksWithLines(doc.content)),
    [doc, isCodeDoc]
  );

  useEffect(() => {
    if (isCodeDoc || !activeLine || blocks.length === 0) return;
    const match =
      blocks.find((b) => activeLine >= b.startLine && activeLine <= b.endLine) ??
      blocks.find((b) => b.startLine >= activeLine) ??
      blocks[blocks.length - 1];
    if (match) {
      const el = blockRefs.current.get(match.id);
      el?.scrollIntoView({ behavior: "smooth", block: "center" });
    }
  }, [isCodeDoc, activeLine, blocks, jumpSeq]);

  const updateSessionComments = useCallback(
    (updater: (prev: MarkdownReviewComment[]) => MarkdownReviewComment[]) => {
      if (!activePath) return;
      setReviewsStore((prev) => {
        const sessionMap = { ...(prev[sessionId] ?? {}) };
        const nextList = updater(sessionMap[activePath] ?? []);
        if (nextList.length > 0) {
          sessionMap[activePath] = nextList;
        } else {
          delete sessionMap[activePath];
        }
        const next = { ...prev };
        if (Object.keys(sessionMap).length > 0) {
          next[sessionId] = sessionMap;
        } else {
          delete next[sessionId];
        }
        saveStoredMarkdownReviews(next);
        return next;
      });
    },
    [sessionId, activePath]
  );

  const handleAddComment = useCallback(
    (input: {
      startLine: number;
      endLine: number;
      heading?: string;
      quote: string;
      body: string;
    }) => {
      if (!activePath || !input.body.trim()) return;
      const comment: MarkdownReviewComment = {
        id: `rc-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
        filePath: activePath,
        startLine: input.startLine,
        endLine: Math.max(input.startLine, input.endLine),
        ...(input.heading ? { heading: input.heading } : {}),
        quote: input.quote,
        body: input.body.trim(),
        createdAt: Date.now(),
      };
      updateSessionComments((prev) => [...prev, comment]);
    },
    [activePath, updateSessionComments]
  );

  const handleSave = async (force = false) => {
    if (!doc || isCodeDoc) return;
    setSaving(true);
    setDocError(null);
    setNotice(null);
    try {
      const saved = await saveSessionMarkdownFile(sessionId, {
        path: doc.path,
        content: editorText,
        expectedHash: doc.hash,
        force,
      });
      setDoc({
        ...doc,
        path: saved.path,
        content: editorText,
        hash: saved.hash,
        sizeBytes: saved.sizeBytes,
        updatedAt: saved.updatedAt,
      });
      setConflictDoc(null);
      setLastSavedAgentPath(doc.agentPath);
      setNotice("Saved");
      void loadFiles();
    } catch (err) {
      if (err instanceof MarkdownConflictError) {
        setConflictDoc(err.current);
      } else {
        setDocError(formatApiError(err, "Unable to save Markdown file."));
      }
    } finally {
      setSaving(false);
    }
  };

  const handleSubmitReview = async () => {
    if (!doc) return;
    const prompt = formatMarkdownReviewPrompt(doc.agentPath || doc.path, activeComments, overallNote);
    if (!prompt.trim()) return;
    setSubmittingReview(true);
    try {
      await onSendPrompt(prompt);
      updateSessionComments(() => []);
      setOverallNote("");
      setTrayExpanded(false);
      setNotice("Review sent to chat");
    } finally {
      setSubmittingReview(false);
    }
  };

  const handleNotifyEdits = async () => {
    if (!lastSavedAgentPath) return;
    const target = lastSavedAgentPath;
    setLastSavedAgentPath(null);
    await onSendPrompt(
      `I've updated \`${target}\` on disk. Please review the latest file contents before continuing.`
    );
    setNotice("Notified agent");
  };

  const filteredFiles = useMemo(
    () =>
      files.filter((f) => {
        if (fileFilter === "all") return true;
        return f.kind === fileFilter;
      }),
    [files, fileFilter]
  );

  const { commentsByBlockId, unanchoredComments } = useMemo(() => {
    const byBlock: Record<string, MarkdownReviewComment[]> = {};
    const unanchored: MarkdownReviewComment[] = [];
    for (const c of activeComments) {
      const match = blocks.find((b) => c.startLine >= b.startLine && c.startLine <= b.endLine);
      if (match) {
        if (!byBlock[match.id]) byBlock[match.id] = [];
        byBlock[match.id].push(c);
      } else {
        unanchored.push(c);
      }
    }
    return { commentsByBlockId: byBlock, unanchoredComments: unanchored };
  }, [blocks, activeComments]);

  const langLabel = formatLanguageLabel(doc?.language, doc?.path ?? activePath ?? undefined);

  return (
    <div className="md-panel">
      <div className="md-panel-header">
        <div className="md-panel-title-wrap">
          <span aria-hidden="true">{isCodeDoc ? "📄" : "📘"}</span>
          <span className="md-panel-title" title={doc?.path ?? activePath ?? "Workspace Files"}>
            {doc?.displayPath ?? activePath ?? "Workspace Files"}
          </span>
          {doc?.scope === "artifact" && <span className="md-panel-badge">Artifact</span>}
          {doc && isCodeDoc && (
            <span className="md-panel-badge">{langLabel} · Read-only</span>
          )}
          {isDirty && <span className="md-panel-dirty" title="Unsaved changes">•</span>}
        </div>
        <div className="md-panel-actions">
          <button
            type="button"
            className={`btn btn--sm${showFileList ? " btn--primary" : ""}`}
            onClick={() => {
              setShowFileList((v) => !v);
              void loadFiles();
            }}
          >
            Files ({files.length})
          </button>
          {doc && !isCodeDoc && (
            <>
              <button
                type="button"
                className={`btn btn--sm${mode === "read" ? " btn--primary" : ""}`}
                onClick={() => setMode("read")}
              >
                Read
              </button>
              <button
                type="button"
                className={`btn btn--sm${mode === "edit" ? " btn--primary" : ""}`}
                onClick={() => {
                  if (!isDirty) setEditorText(doc.content);
                  setMode("edit");
                }}
              >
                Edit
              </button>
              {mode === "edit" && (
                <button
                  type="button"
                  className="btn btn--sm btn--primary"
                  disabled={!isDirty || saving}
                  onClick={() => void handleSave(false)}
                >
                  {saving ? "Saving..." : "Save"}
                </button>
              )}
            </>
          )}
          {lastSavedAgentPath && !isDirty && (
            <button
              type="button"
              className="btn btn--sm"
              onClick={() => void handleNotifyEdits()}
            >
              Notify agent
            </button>
          )}
          {doc && (
            <button
              type="button"
              className="btn btn--sm"
              title="Copy content"
              onClick={() => {
                void navigator.clipboard?.writeText(mode === "edit" ? editorText : doc.content);
                setNotice("Copied");
              }}
            >
              Copy
            </button>
          )}
          {activePath && (
            <button
              type="button"
              className="btn btn--sm"
              title="Reload"
              onClick={() => void loadDoc(activePath, activeLine, activeEndLine)}
            >
              ↻
            </button>
          )}
          {canOpenInEditor && doc && doc.scope === "workspace" && (
            <button
              type="button"
              className="btn btn--sm"
              title="Open in local editor"
              onClick={() =>
                void openInEditor({
                  targetType: "file",
                  sessionId,
                  path: doc.path,
                  line: activeLine ?? undefined,
                })
              }
            >
              Open
            </button>
          )}
          <button type="button" className="btn btn--sm" aria-label="Close Files panel" onClick={onClose}>
            ✕
          </button>
        </div>
      </div>

      {conflictDoc && (
        <div className="md-panel-conflict">
          <span>File was modified on disk since you opened it.</span>
          <div className="md-panel-conflict-actions">
            <button
              type="button"
              className="btn btn--sm"
              onClick={() => {
                setDoc(conflictDoc);
                setEditorText(conflictDoc.content);
                setConflictDoc(null);
                setNotice("Reloaded from disk");
              }}
            >
              Reload from disk
            </button>
            <button
              type="button"
              className="btn btn--sm btn--danger"
              onClick={() => void handleSave(true)}
            >
              Overwrite anyway
            </button>
          </div>
        </div>
      )}

      {docError && <div className="banner banner--error">{docError}</div>}
      {notice && !docError && <div className="md-panel-notice">{notice}</div>}

      {showFileList ? (
        <div className="md-file-browser">
          <div className="md-file-filter-bar">
            {(["all", "markdown", "code"] as const).map((kind) => (
              <button
                key={kind}
                type="button"
                className={`chip${fileFilter === kind ? " chip--active" : ""}`}
                onClick={() => setFileFilter(kind)}
              >
                {kind === "all" ? "All" : kind === "markdown" ? "Markdown" : "Code"}
              </button>
            ))}
          </div>
          <div className="md-file-list">
            {filesLoading && files.length === 0 ? (
              <div className="md-panel-empty">Loading session files...</div>
            ) : filteredFiles.length === 0 ? (
              <div className="md-panel-empty">
                No session files discovered yet. Click any file link in chat or "Open &amp; review"
                in Diff.
              </div>
            ) : (
              filteredFiles.map((f) => (
                <button
                  key={f.path}
                  type="button"
                  disabled={!f.exists}
                  className={`md-file-row${activePath === f.path ? " is-active" : ""}`}
                  onClick={() => void loadDoc(f.path, null, null)}
                >
                  <span className="md-file-row-name">
                    <span aria-hidden="true">{f.kind === "markdown" ? "📘" : "📄"}</span>
                    <span>{f.displayPath}</span>
                    {f.scope === "artifact" && <span className="md-panel-badge">Artifact</span>}
                  </span>
                  <span className="md-file-row-meta">
                    {f.exists ? formatLanguageLabel(f.language, f.path) : "Deleted"}
                  </span>
                </button>
              ))
            )}
          </div>
        </div>
      ) : docLoading ? (
        <div className="md-panel-empty">Loading file...</div>
      ) : doc ? (
        isCodeDoc ? (
          <CodeReadView
            sessionId={sessionId}
            scope={doc.scope}
            language={doc.language}
            refreshSignal={refreshSignal}
            filePath={doc.path}
            content={doc.content}
            activeLine={activeLine}
            activeEndLine={activeEndLine}
            jumpSeq={jumpSeq}
            comments={activeComments}
            onSelectRange={(s, e) => {
              setActiveLine(s);
              setActiveEndLine(e > s ? e : null);
            }}
            onAddComment={handleAddComment}
            onUpdateComment={(id, body) =>
              updateSessionComments((prev) =>
                prev.map((c) => (c.id === id ? { ...c, body } : c))
              )
            }
            onDeleteComment={(id) =>
              updateSessionComments((prev) => prev.filter((c) => c.id !== id))
            }
          />
        ) : mode === "edit" ? (
          <div className="md-panel-editor-wrap">
            <textarea
              className="md-panel-editor"
              value={editorText}
              onChange={(e) => setEditorText(e.target.value)}
            />
          </div>
        ) : (
          <div className="md-panel-read-scroll">
            {blocks.map((block) => {
              const highlighted =
                activeLine !== null &&
                activeLine >= block.startLine &&
                activeLine <= block.endLine;
              const blockComments = commentsByBlockId[block.id] ?? [];
              return (
                <div
                  key={block.id}
                  ref={(el) => {
                    if (el) blockRefs.current.set(block.id, el);
                    else blockRefs.current.delete(block.id);
                  }}
                  className={`md-review-block${highlighted ? " is-highlighted" : ""}`}
                >
                  <div className="md-review-block-row">
                    <div className="md-review-block-content">
                      <MarkdownContent
                        content={block.rawMarkdown}
                        onOpenFileLink={(p, l, el) => void loadDoc(p, l ?? null, el ?? null)}
                      />
                    </div>
                    <button
                      type="button"
                      className="md-review-block-btn"
                      title="Comment on this block"
                      onClick={() => {
                        setMdCommentBlockId(block.id);
                        setMdCommentBody("");
                      }}
                    >
                      💬 {block.endLine > block.startLine ? `L${block.startLine}–${block.endLine}` : `L${block.startLine}`}
                    </button>
                  </div>

                  {mdCommentBlockId === block.id && (
                    <div className="md-inline-comment-box">
                      <textarea
                        className="md-inline-comment-textarea"
                        rows={3}
                        placeholder="Write a review comment..."
                        value={mdCommentBody}
                        onChange={(e) => setMdCommentBody(e.target.value)}
                      />
                      <div className="md-inline-comment-actions">
                        <button
                          type="button"
                          className="btn btn--sm"
                          onClick={() => setMdCommentBlockId(null)}
                        >
                          Cancel
                        </button>
                        <button
                          type="button"
                          className="btn btn--sm btn--primary"
                          disabled={!mdCommentBody.trim()}
                          onClick={() => {
                            handleAddComment({
                              startLine: block.startLine,
                              endLine: block.endLine,
                              heading: block.heading,
                              quote: block.plainExcerpt,
                              body: mdCommentBody,
                            });
                            setMdCommentBlockId(null);
                            setMdCommentBody("");
                          }}
                        >
                          Add comment
                        </button>
                      </div>
                    </div>
                  )}

                  {blockComments.map((c) => (
                    <div key={c.id} className="md-inline-comment-card">
                      <div className="md-inline-comment-head">
                        <span>
                          {c.endLine > c.startLine
                            ? `L${c.startLine}–L${c.endLine}`
                            : `L${c.startLine}`}
                        </span>
                        <div className="md-inline-comment-card-btns">
                          <button
                            type="button"
                            className="btn btn--sm"
                            onClick={() => {
                              setEditingCommentId(c.id);
                              setEditingBody(c.body);
                            }}
                          >
                            Edit
                          </button>
                          <button
                            type="button"
                            className="btn btn--sm"
                            onClick={() =>
                              updateSessionComments((prev) => prev.filter((x) => x.id !== c.id))
                            }
                          >
                            Delete
                          </button>
                        </div>
                      </div>
                      {editingCommentId === c.id ? (
                        <>
                          <textarea
                            className="md-inline-comment-textarea"
                            rows={2}
                            value={editingBody}
                            onChange={(e) => setEditingBody(e.target.value)}
                          />
                          <div className="md-inline-comment-actions">
                            <button
                              type="button"
                              className="btn btn--sm"
                              onClick={() => setEditingCommentId(null)}
                            >
                              Cancel
                            </button>
                            <button
                              type="button"
                              className="btn btn--sm btn--primary"
                              onClick={() => {
                                if (editingBody.trim()) {
                                  updateSessionComments((prev) =>
                                    prev.map((x) =>
                                      x.id === c.id ? { ...x, body: editingBody.trim() } : x
                                    )
                                  );
                                  setEditingCommentId(null);
                                }
                              }}
                            >
                              Save
                            </button>
                          </div>
                        </>
                      ) : (
                        <div className="md-inline-comment-body">{c.body}</div>
                      )}
                    </div>
                  ))}
                </div>
              );
            })}

            {unanchoredComments.length > 0 && (
              <div className="md-unanchored-section">
                <div className="md-unanchored-title">
                  Unanchored comments ({unanchoredComments.length})
                </div>
                {unanchoredComments.map((c) => (
                  <div key={c.id} className="md-inline-comment-card">
                    <div className="md-inline-comment-head">
                      <span>
                        {c.endLine > c.startLine
                          ? `L${c.startLine}–L${c.endLine}`
                          : `L${c.startLine}`}
                      </span>
                      <button
                        type="button"
                        className="btn btn--sm"
                        onClick={() =>
                          updateSessionComments((prev) => prev.filter((x) => x.id !== c.id))
                        }
                      >
                        Delete
                      </button>
                    </div>
                    <div className="md-inline-comment-body">{c.body}</div>
                  </div>
                ))}
              </div>
            )}
          </div>
        )
      ) : (
        <div className="md-panel-empty">Select a file to view or review.</div>
      )}

      {doc && (activeComments.length > 0 || trayExpanded) && (
        <div className="md-review-tray">
          <div className="md-review-tray-head">
            <button
              type="button"
              className="md-review-tray-toggle"
              onClick={() => setTrayExpanded((v) => !v)}
            >
              {trayExpanded ? "▾" : "▸"} Review Tray ({activeComments.length})
            </button>
            <button
              type="button"
              className="btn btn--sm btn--primary"
              disabled={submittingReview || (activeComments.length === 0 && !overallNote.trim())}
              onClick={() => void handleSubmitReview()}
            >
              {submittingReview ? "Sending..." : "Send review"}
            </button>
          </div>
          {trayExpanded && (
            <div className="md-review-tray-body">
              <div className="md-review-tray-list">
                {activeComments.map((c) => (
                  <div
                    key={c.id}
                    className="md-review-tray-item"
                    onClick={() => {
                      setMode("read");
                      setActiveLine(c.startLine);
                      setActiveEndLine(c.endLine > c.startLine ? c.endLine : null);
                      setJumpSeq((s) => s + 1);
                    }}
                  >
                    <span className="md-review-tray-line">
                      {c.endLine > c.startLine ? `L${c.startLine}–L${c.endLine}` : `L${c.startLine}`}
                    </span>
                    <span className="md-review-tray-text">{c.body}</span>
                    <button
                      type="button"
                      className="btn btn--sm"
                      onClick={(e) => {
                        e.stopPropagation();
                        updateSessionComments((prev) => prev.filter((x) => x.id !== c.id));
                      }}
                    >
                      ×
                    </button>
                  </div>
                ))}
              </div>
              <input
                type="text"
                className="md-review-note-input"
                placeholder="Overall review note (optional)..."
                value={overallNote}
                onChange={(e) => setOverallNote(e.target.value)}
              />
            </div>
          )}
        </div>
      )}
    </div>
  );
}
