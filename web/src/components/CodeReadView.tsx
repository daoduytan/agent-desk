import { Fragment, useEffect, useMemo, useRef, useState } from "react";
import { getSessionMarkdownFileGitChanges } from "../api";
import type { MarkdownReviewComment } from "../lib/markdownReview";
import { tokenizeLines } from "../lib/syntaxHighlight";
import type { FileLineChanges, SessionFileScope } from "../types";

const VIRTUALIZE_THRESHOLD = 250;
const LINE_HEIGHT_PX = 20;
const OVERSCAN = 40;

export interface CodeReadViewProps {
  sessionId?: string;
  scope?: SessionFileScope;
  language?: string;
  refreshSignal?: number;
  filePath: string;
  content: string;
  activeLine: number | null;
  activeEndLine: number | null;
  jumpSeq: number;
  comments: MarkdownReviewComment[];
  onSelectRange: (startLine: number, endLine: number) => void;
  onAddComment: (input: { startLine: number; endLine: number; quote: string; body: string }) => void;
  onUpdateComment: (commentId: string, body: string) => void;
  onDeleteComment: (commentId: string) => void;
}

export function CodeReadView({
  sessionId,
  scope,
  language,
  refreshSignal,
  filePath,
  content,
  activeLine,
  activeEndLine,
  jumpSeq,
  comments,
  onSelectRange,
  onAddComment,
  onUpdateComment,
  onDeleteComment,
}: CodeReadViewProps) {
  const lines = useMemo(
    () => content.replace(/\r\n/g, "\n").replace(/\r/g, "\n").split("\n"),
    [content]
  );
  const highlightedLines = useMemo(
    () => tokenizeLines(lines, language, filePath),
    [lines, language, filePath]
  );
  const [gitChanges, setGitChanges] = useState<FileLineChanges | null>(null);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const [scrollTop, setScrollTop] = useState(0);
  const [viewportH, setViewportH] = useState(640);
  const [anchorLine, setAnchorLine] = useState<number | null>(activeLine);
  const [composerRange, setComposerRange] = useState<{ start: number; end: number } | null>(null);
  const [composerBody, setComposerBody] = useState("");
  const [editingId, setEditingId] = useState<string | null>(null);
  const [editingBody, setEditingBody] = useState("");

  useEffect(() => {
    setComposerRange(null);
    setComposerBody("");
    setEditingId(null);
    setAnchorLine(activeLine);
  }, [filePath]);

  useEffect(() => {
    if (!sessionId || (scope !== undefined && scope !== "workspace")) {
      setGitChanges(null);
      return;
    }
    let cancelled = false;
    setGitChanges(null);
    getSessionMarkdownFileGitChanges(sessionId, filePath)
      .then((res) => {
        if (!cancelled) setGitChanges(res);
      })
      .catch(() => {
        if (!cancelled) setGitChanges(null);
      });
    return () => {
      cancelled = true;
    };
  }, [sessionId, filePath, scope, refreshSignal]);

  const deletedMarkerSet = useMemo(
    () => new Set(gitChanges?.deletedMarkers ?? []),
    [gitChanges]
  );

  useEffect(() => {
    if (!activeLine || !scrollRef.current) return;
    const el = scrollRef.current;
    const vh = el.clientHeight || 640;
    const targetTop = Math.max(
      0,
      (activeLine - 1) * LINE_HEIGHT_PX - Math.max(0, (vh - LINE_HEIGHT_PX) / 2)
    );
    el.scrollTop = targetTop;
    setScrollTop(targetTop);
  }, [filePath, activeLine, jumpSeq]);

  const commentsByEndLine = useMemo(() => {
    const map = new Map<number, MarkdownReviewComment[]>();
    for (const c of comments) {
      const anchor = Math.min(Math.max(c.endLine, c.startLine), Math.max(1, lines.length));
      const arr = map.get(anchor) ?? [];
      arr.push(c);
      map.set(anchor, arr);
    }
    return map;
  }, [comments, lines.length]);

  const virtualized = lines.length > VIRTUALIZE_THRESHOLD;
  const startIdx = virtualized
    ? Math.max(0, Math.floor(scrollTop / LINE_HEIGHT_PX) - OVERSCAN)
    : 0;
  const endIdx = virtualized
    ? Math.min(lines.length, Math.ceil((scrollTop + viewportH) / LINE_HEIGHT_PX) + OVERSCAN)
    : lines.length;

  const selStart = activeLine;
  const selEnd = activeEndLine ?? activeLine;

  const handleLineClick = (lineNum: number, shiftKey: boolean) => {
    if (shiftKey && anchorLine !== null) {
      const s = Math.min(anchorLine, lineNum);
      const e = Math.max(anchorLine, lineNum);
      onSelectRange(s, e);
    } else {
      setAnchorLine(lineNum);
      onSelectRange(lineNum, lineNum);
    }
  };

  const openComposerForSelection = () => {
    if (!selStart || !selEnd) return;
    setEditingId(null);
    setComposerRange({ start: selStart, end: selEnd });
    setComposerBody("");
  };

  const submitComposer = () => {
    if (!composerRange || !composerBody.trim()) return;
    const quote = lines.slice(composerRange.start - 1, composerRange.end).join("\n");
    onAddComment({
      startLine: composerRange.start,
      endLine: composerRange.end,
      quote,
      body: composerBody.trim(),
    });
    setComposerRange(null);
    setComposerBody("");
  };

  return (
    <div className="code-read-root">
      {selStart && selEnd && (
        <div className="code-read-selection-bar">
          <span>
            {selEnd > selStart ? `Lines ${selStart}–${selEnd}` : `Line ${selStart}`} (Shift+click
            to select range)
          </span>
          <button
            type="button"
            className="btn btn--sm btn--primary"
            onClick={openComposerForSelection}
          >
            Comment
          </button>
        </div>
      )}
      <div
        ref={scrollRef}
        className="code-read-scroll"
        onScroll={(e) => {
          setScrollTop(e.currentTarget.scrollTop);
          if (e.currentTarget.clientHeight > 0) setViewportH(e.currentTarget.clientHeight);
        }}
      >
        {virtualized && startIdx > 0 && (
          <div style={{ height: startIdx * LINE_HEIGHT_PX }} aria-hidden="true" />
        )}
        {lines.slice(startIdx, endIdx).map((lineText, idx) => {
          const lineIdx = startIdx + idx;
          const lineNum = lineIdx + 1;
          const highlighted =
            selStart !== null && selEnd !== null && lineNum >= selStart && lineNum <= selEnd;
          const changeKind = gitChanges?.lines[String(lineNum)];
          const hasDeletedMarker = deletedMarkerSet.has(lineNum);
          const rowClasses = ["code-read-row"];
          if (highlighted) rowClasses.push("is-highlighted");
          if (changeKind === "added") rowClasses.push("is-git-added");
          else if (changeKind === "modified") rowClasses.push("is-git-modified");
          if (changeKind === "deletedAbove" || (hasDeletedMarker && changeKind !== "deletedBelow")) {
            rowClasses.push("is-git-del-above");
          }
          if (changeKind === "deletedBelow") rowClasses.push("is-git-del-below");
          const tokens = highlightedLines[lineIdx];
          const lineComments = commentsByEndLine.get(lineNum) ?? [];
          const showComposer = composerRange !== null && composerRange.end === lineNum;
          return (
            <Fragment key={lineNum}>
              <div
                data-line={lineNum}
                className={rowClasses.join(" ")}
                onClick={(e) => handleLineClick(lineNum, e.shiftKey)}
              >
                <span className="code-read-git-marker" aria-hidden="true" />
                <span className="code-read-gutter">{lineNum}</span>
                <span className="code-read-text">
                  {tokens && tokens.length > 0
                    ? tokens.map((tok, tIdx) =>
                        tok.kind === "plain" ? (
                          tok.text
                        ) : (
                          <span key={tIdx} className={`tok tok-${tok.kind}`}>
                            {tok.text}
                          </span>
                        )
                      )
                    : lineText || " "}
                </span>
              </div>
              {showComposer && (
                <div className="md-inline-comment-box">
                  <div className="md-inline-comment-title">
                    Comment on{" "}
                    {composerRange.end > composerRange.start
                      ? `Lines ${composerRange.start}–${composerRange.end}`
                      : `Line ${composerRange.start}`}
                  </div>
                  <textarea
                    className="md-inline-comment-textarea"
                    rows={3}
                    placeholder="Write a review comment..."
                    value={composerBody}
                    onChange={(e) => setComposerBody(e.target.value)}
                  />
                  <div className="md-inline-comment-actions">
                    <button
                      type="button"
                      className="btn btn--sm"
                      onClick={() => setComposerRange(null)}
                    >
                      Cancel
                    </button>
                    <button
                      type="button"
                      className="btn btn--sm btn--primary"
                      disabled={!composerBody.trim()}
                      onClick={submitComposer}
                    >
                      Add comment
                    </button>
                  </div>
                </div>
              )}
              {lineComments.map((c) => (
                <div key={c.id} className="md-inline-comment-card">
                  <div className="md-inline-comment-head">
                    <span>
                      {c.endLine > c.startLine ? `L${c.startLine}–L${c.endLine}` : `L${c.startLine}`}
                    </span>
                    <div className="md-inline-comment-card-btns">
                      <button
                        type="button"
                        className="btn btn--sm"
                        onClick={() => {
                          setEditingId(c.id);
                          setEditingBody(c.body);
                        }}
                      >
                        Edit
                      </button>
                      <button
                        type="button"
                        className="btn btn--sm"
                        onClick={() => onDeleteComment(c.id)}
                      >
                        Delete
                      </button>
                    </div>
                  </div>
                  {editingId === c.id ? (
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
                          onClick={() => setEditingId(null)}
                        >
                          Cancel
                        </button>
                        <button
                          type="button"
                          className="btn btn--sm btn--primary"
                          onClick={() => {
                            if (editingBody.trim()) {
                              onUpdateComment(c.id, editingBody.trim());
                              setEditingId(null);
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
            </Fragment>
          );
        })}
        {virtualized && endIdx < lines.length && (
          <div style={{ height: (lines.length - endIdx) * LINE_HEIGHT_PX }} aria-hidden="true" />
        )}
      </div>
    </div>
  );
}
