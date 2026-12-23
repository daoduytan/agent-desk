import { useEffect, useState } from "react";
import type {
  AgentType,
  ServerStreamingTurn,
  StreamingBlock,
  StreamingToolCall,
} from "../types";
import { agentDisplayName } from "../lib/agents";
import {
  resolveStreamingBlocks,
  streamingToolGroupBadges,
} from "../lib/streamingTurn";
import { CodingAgentIcon } from "./CodingAgentIcon";
import { MarkdownContent } from "./MarkdownContent";
import { StatusSpinner } from "./StatusSpinner";

const THINKING_PREVIEW_MAX_CHARS = 80;
const TOOL_TITLE_MAX_CHARS = 96;

function collapseOneLine(text: string): string {
  return String(text || "").replace(/\s+/g, " ").trim();
}

function truncateChars(text: string, maxChars: number): string {
  const chars = Array.from(text);
  if (chars.length <= maxChars) return text;
  return `${chars.slice(0, maxChars).join("")}...`;
}

function formatThinkingHeader(
  isLast: boolean,
  expanded: boolean,
  text: string
): string {
  if (expanded) {
    return isLast ? "Đang suy nghĩ..." : "Suy nghĩ";
  }
  const preview = truncateChars(collapseOneLine(text), THINKING_PREVIEW_MAX_CHARS);
  return preview ? `Suy nghĩ — ${preview}` : "Suy nghĩ";
}

function formatToolGroupHeader(calls: readonly StreamingToolCall[]): string {
  const total = calls.length;
  const running = calls.filter((c) => c.status === "running").length;
  if (running > 0) {
    if (total === 1) return "Đang chạy 1 công cụ...";
    const done = Math.max(0, total - running);
    return `Đang chạy công cụ (${done}/${total})`;
  }
  return total === 1 ? "Đã chạy 1 bước công cụ" : `Đã chạy ${total} bước công cụ`;
}

function hasAnyRunningTool(blocks: readonly StreamingBlock[]): boolean {
  return blocks.some(
    (b) =>
      b.kind === "toolGroup" && b.calls.some((c) => c.status === "running")
  );
}

export function StreamingTurnView({
  turn,
  agentType,
  modelLabel,
  onOpenFileLink,
}: {
  turn: ServerStreamingTurn;
  agentType?: AgentType;
  modelLabel?: string;
  onOpenFileLink?: (path: string) => void;
}) {
  const turnKey = `${turn.sessionId}:${turn.startedAt}`;
  const [thinkingOverrides, setThinkingOverrides] = useState<
    Record<string, boolean>
  >({});
  const [groupOverrides, setGroupOverrides] = useState<Record<string, boolean>>(
    {}
  );
  const [stepExpanded, setStepExpanded] = useState<Record<string, boolean>>({});

  useEffect(() => {
    setThinkingOverrides({});
    setGroupOverrides({});
    setStepExpanded({});
  }, [turnKey]);

  const blocks = resolveStreamingBlocks(turn);
  const showHeaderActivity =
    Boolean(turn.activity && turn.activity.trim().length > 0) &&
    !hasAnyRunningTool(blocks);

  const toggleThinking = (blockId: string, isLast: boolean) => {
    setThinkingOverrides((prev) => {
      const current = prev[blockId] ?? isLast;
      return { ...prev, [blockId]: !current };
    });
  };

  const toggleGroup = (blockId: string) => {
    setGroupOverrides((prev) => {
      const current = prev[blockId] ?? true;
      return { ...prev, [blockId]: !current };
    });
  };

  const toggleStep = (callId: string) => {
    setStepExpanded((prev) => ({ ...prev, [callId]: !prev[callId] }));
  };

  return (
    <div className="msg-row msg-row--assistant">
      <div className="msg-bubble msg-bubble--assistant msg-bubble--streaming">
        <div className="streaming-header">
          {agentType ? (
            <span className="msg-assistant-header msg-assistant-header--inline">
              <CodingAgentIcon agentType={agentType} size={13} />
              <span className="msg-model-label">
                {modelLabel || agentDisplayName(agentType)}
              </span>
            </span>
          ) : (
            <span>Agent đang phản hồi</span>
          )}
          <span className="streaming-dots">
            <span />
            <span />
            <span />
          </span>
        </div>

        {showHeaderActivity && (
          <div className="streaming-activity-chip" title={turn.activity}>
            {truncateChars(collapseOneLine(turn.activity ?? ""), TOOL_TITLE_MAX_CHARS)}
          </div>
        )}

        {blocks.length === 0 ? (
          <div className="streaming-placeholder">Đang suy nghĩ...</div>
        ) : (
          <div className="streaming-blocks">
            {blocks.map((block, idx) => {
              const isLast = idx === blocks.length - 1;

              if (block.kind === "thinking") {
                const expanded = thinkingOverrides[block.id] ?? isLast;
                const label = formatThinkingHeader(isLast, expanded, block.text);
                return (
                  <div key={block.id} className="streaming-thinking">
                    <button
                      type="button"
                      className="streaming-thinking-toggle"
                      aria-expanded={expanded}
                      onClick={() => toggleThinking(block.id, isLast)}
                    >
                      <span className="streaming-chevron">
                        {expanded ? "▾" : "▸"}
                      </span>
                      {isLast && expanded && (
                        <StatusSpinner status="running" size="sm" />
                      )}
                      <span className="streaming-thinking-label">{label}</span>
                    </button>
                    {expanded && (
                      <div className="streaming-thinking-body">{block.text}</div>
                    )}
                  </div>
                );
              }

              if (block.kind === "toolGroup") {
                const expanded = groupOverrides[block.id] ?? true;
                const runningCount = block.calls.filter(
                  (c) => c.status === "running"
                ).length;
                const failedCount = block.calls.filter(
                  (c) => c.status === "failed"
                ).length;
                const badges = streamingToolGroupBadges(block.calls);
                const groupLabel = formatToolGroupHeader(block.calls);

                return (
                  <div key={block.id} className="streaming-tool-group">
                    <button
                      type="button"
                      className="streaming-tool-group-header"
                      aria-expanded={expanded}
                      onClick={() => toggleGroup(block.id)}
                    >
                      <span className="streaming-tool-group-title">
                        <span className="streaming-chevron">
                          {expanded ? "▾" : "▸"}
                        </span>
                        {runningCount > 0 ? (
                          <StatusSpinner status="running" size="sm" />
                        ) : failedCount > 0 ? (
                          <span
                            className="streaming-tool-status streaming-tool-status--failed"
                            aria-hidden="true"
                          >
                            ✕
                          </span>
                        ) : (
                          <span
                            className="streaming-tool-status streaming-tool-status--completed"
                            aria-hidden="true"
                          >
                            ✓
                          </span>
                        )}
                        <span className="streaming-tool-group-label">
                          {groupLabel}
                        </span>
                      </span>
                      <span className="tool-group-badges">
                        {badges.map(([name, count]) => (
                          <span key={name} className="tool-group-badge">
                            {name}
                            {count > 1 ? ` ×${count}` : ""}
                          </span>
                        ))}
                      </span>
                    </button>

                    {expanded && (
                      <div className="streaming-tool-list">
                        {block.calls.map((call, stepIdx) => {
                          const hasDetail = Boolean(
                            (call.args && call.args.length > 0) ||
                              (call.output && call.output.length > 0)
                          );
                          const isOpen = hasDetail && Boolean(stepExpanded[call.id]);
                          const shortTitle = truncateChars(
                            collapseOneLine(call.title),
                            TOOL_TITLE_MAX_CHARS
                          );
                          const rowKey = `${call.id}-${stepIdx}`;

                          return (
                            <div key={rowKey} className="streaming-tool-step">
                              {hasDetail ? (
                                <button
                                  type="button"
                                  className={`streaming-tool-step-row streaming-tool-step-row--interactive streaming-tool-step-row--${call.status}`}
                                  aria-expanded={isOpen}
                                  title={call.title}
                                  onClick={() => toggleStep(call.id)}
                                >
                                  <span className="streaming-tool-step-main">
                                    {call.status === "running" ? (
                                      <StatusSpinner status="running" size="sm" />
                                    ) : call.status === "failed" ? (
                                      <span
                                        className="streaming-tool-status streaming-tool-status--failed"
                                        aria-label="Lỗi"
                                      >
                                        ✕
                                      </span>
                                    ) : (
                                      <span
                                        className="streaming-tool-status streaming-tool-status--completed"
                                        aria-label="Hoàn thành"
                                      >
                                        ✓
                                      </span>
                                    )}
                                    <span className="streaming-tool-step-title">
                                      {shortTitle}
                                    </span>
                                  </span>
                                  <span className="streaming-chevron">
                                    {isOpen ? "▾" : "▸"}
                                  </span>
                                </button>
                              ) : (
                                <div
                                  className={`streaming-tool-step-row streaming-tool-step-row--${call.status}`}
                                  title={call.title}
                                >
                                  <span className="streaming-tool-step-main">
                                    {call.status === "running" ? (
                                      <StatusSpinner status="running" size="sm" />
                                    ) : call.status === "failed" ? (
                                      <span
                                        className="streaming-tool-status streaming-tool-status--failed"
                                        aria-label="Lỗi"
                                      >
                                        ✕
                                      </span>
                                    ) : (
                                      <span
                                        className="streaming-tool-status streaming-tool-status--completed"
                                        aria-label="Hoàn thành"
                                      >
                                        ✓
                                      </span>
                                    )}
                                    <span className="streaming-tool-step-title">
                                      {shortTitle}
                                    </span>
                                  </span>
                                </div>
                              )}

                              {isOpen && (
                                <div className="streaming-tool-detail">
                                  {call.args && call.args.length > 0 && (
                                    <div className="streaming-tool-detail-section">
                                      <div className="streaming-tool-detail-heading">
                                        Arguments
                                      </div>
                                      <pre className="streaming-tool-detail-pre streaming-tool-detail-pre--args">
                                        {call.args}
                                      </pre>
                                    </div>
                                  )}
                                  {call.output && call.output.length > 0 && (
                                    <div className="streaming-tool-detail-section">
                                      <div className="streaming-tool-detail-heading">
                                        Output
                                      </div>
                                      <pre className="streaming-tool-detail-pre streaming-tool-detail-pre--output">
                                        {call.output}
                                      </pre>
                                      {call.outputTruncated && (
                                        <div className="streaming-tool-truncated-note">
                                          Showing latest output (truncated)
                                        </div>
                                      )}
                                    </div>
                                  )}
                                </div>
                              )}
                            </div>
                          );
                        })}
                      </div>
                    )}
                  </div>
                );
              }

              return (
                <MarkdownContent
                  key={block.id}
                  content={block.text}
                  onOpenFileLink={onOpenFileLink}
                />
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
}
