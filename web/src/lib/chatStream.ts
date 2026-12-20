import type { ChatMessage } from "../types.ts";

function collapseOneLine(text: string): string {
  return String(text || "").replace(/\s+/g, " ").trim();
}

export function isToolOnlyMessage(msg: ChatMessage): boolean {
  const role = String(msg.role || "").trim().toLowerCase();
  if (role === "tool") return true;
  if (role !== "assistant") return false;
  if ((msg.attachments && msg.attachments.length > 0) || String(msg.thinking || "").trim()) {
    return false;
  }
  const text = String(msg.content || "").trim();
  if (!text) return true;
  const toolName = String(msg.toolName || "").trim();
  if (toolName) {
    return (
      text.startsWith("Running command:") ||
      text.startsWith("Tool:") ||
      text.startsWith("Chạy lệnh:") ||
      text.startsWith("Công cụ:") ||
      text.startsWith(`${toolName}:`)
    );
  }
  return false;
}

function parseToolArgs(raw: string): Record<string, unknown> | null {
  const trimmed = String(raw || "").trim();
  if (!trimmed) return null;
  try {
    const parsed = JSON.parse(trimmed);
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
      return parsed as Record<string, unknown>;
    }
  } catch {
    // ignore malformed tool args
  }
  return null;
}

export function formatToolStepLabel(step: ChatMessage): string {
  if (step.role !== "tool") {
    return collapseOneLine(step.content || step.toolName || "Internal thinking");
  }
  const toolName = String(step.toolName || "").trim();
  const args = parseToolArgs(step.toolArgs);
  if (args) {
    const cmdRaw =
      typeof args.command === "string"
        ? args.command
        : typeof args.CommandLine === "string"
          ? args.CommandLine
          : "";
    if (toolName === "run_command" || cmdRaw) {
      const cmd = collapseOneLine(cmdRaw);
      if (cmd) {
        const exitSuffix =
          typeof args.exitCode === "number" && args.exitCode !== 0 ? ` (exit ${args.exitCode})` : "";
        return `${toolName || "run_command"}: ${cmd}${exitSuffix}`;
      }
    }
    if (typeof args.query === "string" && args.query.trim()) {
      return `${toolName || "web_search"}: ${collapseOneLine(args.query)}`;
    }
    const pathVal =
      typeof args.path === "string"
        ? args.path
        : typeof args.Path === "string"
          ? args.Path
          : "";
    if (pathVal.trim()) {
      return `${toolName || "tool"}: ${pathVal.trim()}`;
    }
  }
  if (toolName) return toolName;
  const firstLine = String(step.content || "")
    .split(/\r?\n/)
    .map((l) => l.trim())
    .find(Boolean);
  return firstLine || "Tool step";
}

export function getExpandableToolOutput(step: ChatMessage, label: string): string | null {
  if (String(step.role || "").trim().toLowerCase() === "tool") {
    const raw = String(step.content || "").trim();
    if (raw) {
      const normRaw = collapseOneLine(raw);
      const normLabel = collapseOneLine(label);
      const toolName = String(step.toolName || "").trim();
      const redundant =
        normRaw === normLabel ||
        (Boolean(toolName) && (normRaw === `Tool: ${toolName}` || normRaw === toolName));
      if (!redundant) return raw;
    }
  }
  const args = String(step.toolArgs || "").trim();
  return args || null;
}

export function toolGroupSummaryBadges(steps: ChatMessage[]): Array<[string, number]> {
  const counts = new Map<string, number>();
  for (const s of steps) {
    const label = String(s.toolName || "").trim() || "thinking";
    counts.set(label, (counts.get(label) ?? 0) + 1);
  }
  return Array.from(counts.entries()).slice(0, 4);
}

export type ChatStreamItem =
  | { type: "message"; key: string; message: ChatMessage; index: number }
  | { type: "tool_group"; key: string; steps: ChatMessage[] }
  | { type: "branch_divider"; key: string };

export function buildChatStreamItems(
  messages: ChatMessage[],
  opts: { hasBranchOrigin?: boolean; hasMoreMessages?: boolean } = {}
): ChatStreamItem[] {
  const items: ChatStreamItem[] = [];
  let pendingTools: ChatMessage[] = [];
  const hasBranchOrigin = Boolean(opts.hasBranchOrigin);
  const hasAnyBranchContext = hasBranchOrigin && messages.some((m) => Boolean(m.isBranchContext));
  let sawBranchContext = false;
  let dividerInserted = false;

  const flushTools = (suffix: string) => {
    if (pendingTools.length > 0) {
      items.push({ type: "tool_group", key: `tools-${suffix}`, steps: pendingTools });
      pendingTools = [];
    }
  };

  const pushDivider = (suffix: string) => {
    if (!hasBranchOrigin || dividerInserted) return;
    dividerInserted = true;
    items.push({ type: "branch_divider", key: `branch-${suffix}` });
  };

  if (hasBranchOrigin && messages.length > 0 && !hasAnyBranchContext && !opts.hasMoreMessages) {
    pushDivider("top");
  }

  messages.forEach((msg, index) => {
    const isCtx = Boolean(msg.isBranchContext);
    if (hasBranchOrigin && sawBranchContext && !isCtx && !dividerInserted) {
      flushTools(`pre-${msg.id || `${msg.stepIndex}-${index}`}`);
      pushDivider("boundary");
    }
    if (isCtx) sawBranchContext = true;

    if (isToolOnlyMessage(msg)) {
      pendingTools.push(msg);
      return;
    }
    flushTools(msg.id || `${msg.stepIndex}-${index}`);
    items.push({
      type: "message",
      key: msg.id || `msg-${msg.stepIndex}-${index}`,
      message: msg,
      index,
    });
  });

  flushTools("tail");
  if (hasBranchOrigin && sawBranchContext && !dividerInserted) {
    pushDivider("tail");
  }
  return items;
}

export function shouldShowScrollToBottom(
  scrollHeight: number,
  scrollTop: number,
  clientHeight: number,
  threshold = 120
): boolean {
  if (scrollHeight <= clientHeight + 24) return false;
  return Math.max(0, scrollHeight - scrollTop - clientHeight) >= threshold;
}
