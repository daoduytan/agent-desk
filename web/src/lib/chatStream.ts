import {
  isSubagentActive,
  type ChatMessage,
  type SessionStatus,
  type SubagentInfo,
} from "../types.ts";

function collapseOneLine(text: string): string {
  return String(text || "").replace(/\s+/g, " ").trim();
}

function normalizeSubagentId(id: string): string {
  return String(id || "").trim().toLowerCase();
}

function matchesSubagentLaunchTool(toolName: string, toolArgs: string): boolean {
  const trimmed = String(toolName || "").trim().toLowerCase();
  if (trimmed === "invoke_subagent") return true;
  if (trimmed !== "swarm") return false;
  const args = parseToolArgs(toolArgs);
  return typeof args?.action === "string" && args.action.trim().toLowerCase() === "add";
}

function compareAscii(a: string, b: string): number {
  if (a < b) return -1;
  if (a > b) return 1;
  return 0;
}

export function isSynthesizedToolContent(toolName: string, content: string): boolean {
  const tool = String(toolName || "").trim();
  const text = String(content || "").trim();
  if (!tool || !text) return false;
  return (
    text.startsWith("Running command:") ||
    text.startsWith("Tool:") ||
    text.startsWith("Chạy lệnh:") ||
    text.startsWith("Công cụ:") ||
    text.startsWith(`${tool}:`)
  );
}

export function shouldRenderMessageContent(
  msg: ChatMessage,
  isUser: boolean,
  showToolBlock: boolean
): boolean {
  if (!String(msg.content || "").trim()) return false;
  if (!isUser && showToolBlock && isSynthesizedToolContent(msg.toolName, msg.content)) {
    return false;
  }
  return true;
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
  return isSynthesizedToolContent(msg.toolName, text);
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

export function isSubagentLaunchOnlyMessage(msg: ChatMessage): boolean {
  return (
    !msg.isBranchContext &&
    Boolean(msg.spawnedSubagents && msg.spawnedSubagents.length > 0) &&
    isToolOnlyMessage(msg) &&
    matchesSubagentLaunchTool(msg.toolName, msg.toolArgs)
  );
}

export function shouldHideRedundantSubagentToolBlock(msg: ChatMessage): boolean {
  return (
    !msg.isBranchContext &&
    Boolean(msg.spawnedSubagents && msg.spawnedSubagents.length > 0) &&
    matchesSubagentLaunchTool(msg.toolName, msg.toolArgs)
  );
}

export interface ResolvedInlineSubagent {
  id: string;
  name: string;
  role: string;
  status: SessionStatus;
  summary: string;
  activity: string;
  nestingDepth: number;
  hasPendingPermission: boolean;
  updatedAt: number;
  isLive: boolean;
}

function resolveInlineSubagentFromLive(
  live: SubagentInfo,
  fallbackName = "",
  fallbackRole = ""
): ResolvedInlineSubagent {
  return {
    id: live.id,
    name: live.name.trim() || fallbackName,
    role: (live.role ?? "").trim() || fallbackRole,
    status: live.status,
    summary: live.summary ?? "",
    activity: live.activity ?? "",
    nestingDepth: live.nestingDepth ?? 0,
    hasPendingPermission: Boolean(live.hasPendingPermission),
    updatedAt: live.updatedAt,
    isLive: true,
  };
}

function resolveInlineSubagentFromRef(
  id: string,
  name: string,
  role: string,
  live: SubagentInfo | undefined
): ResolvedInlineSubagent {
  if (live) {
    return resolveInlineSubagentFromLive(live, name, role);
  }
  return {
    id,
    name,
    role,
    status: "idle",
    summary: "",
    activity: "",
    nestingDepth: 0,
    hasPendingPermission: false,
    updatedAt: 0,
    isLive: false,
  };
}

export type ChatStreamItem =
  | { type: "message"; key: string; message: ChatMessage; index: number }
  | { type: "tool_group"; key: string; steps: ChatMessage[] }
  | { type: "branch_divider"; key: string }
  | { type: "subagent_group"; key: string; items: ResolvedInlineSubagent[] }
  | { type: "subagents_fallback"; key: string; subagents: SubagentInfo[] };

export function buildChatStreamItems(
  messages: ChatMessage[],
  opts: {
    hasBranchOrigin?: boolean;
    hasMoreMessages?: boolean;
    subagents?: readonly SubagentInfo[];
    isSubagentView?: boolean;
  } = {}
): ChatStreamItem[] {
  const isSubagentView = Boolean(opts.isSubagentView);
  const sessionSubagents = isSubagentView ? [] : (opts.subagents ?? []);
  const liveById = new Map<string, SubagentInfo>();
  const anchoredByStep = new Map<number, SubagentInfo[]>();
  const renderedIds = new Set<string>();
  let firstVisibleStep: number | null = null;
  let lastVisibleStep: number | null = null;

  if (!isSubagentView) {
    for (const sub of sessionSubagents) {
      const norm = normalizeSubagentId(sub.id);
      if (!norm) continue;
      if (!liveById.has(norm)) {
        liveById.set(norm, sub);
      }
      if (typeof sub.parentStepIndex === "number" && Number.isFinite(sub.parentStepIndex)) {
        const bucket = anchoredByStep.get(sub.parentStepIndex);
        if (bucket) {
          bucket.push(sub);
        } else {
          anchoredByStep.set(sub.parentStepIndex, [sub]);
        }
      }
    }
    for (const bucket of anchoredByStep.values()) {
      bucket.sort((a, b) => {
        const orderDiff = (a.spawnOrder ?? 0) - (b.spawnOrder ?? 0);
        if (orderDiff !== 0) return orderDiff;
        return compareAscii(normalizeSubagentId(a.id), normalizeSubagentId(b.id));
      });
    }
    for (const msg of messages) {
      if (msg.isBranchContext) continue;
      firstVisibleStep =
        firstVisibleStep === null ? msg.stepIndex : Math.min(firstVisibleStep, msg.stepIndex);
      lastVisibleStep =
        lastVisibleStep === null ? msg.stepIndex : Math.max(lastVisibleStep, msg.stepIndex);
    }
  }

  const anchoredStepsSorted = isSubagentView
    ? []
    : Array.from(anchoredByStep.keys()).sort((a, b) => a - b);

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

  const collectUnrenderedBucket = (step: number): ResolvedInlineSubagent[] => {
    const bucket = anchoredByStep.get(step);
    if (!bucket) return [];
    const entries: ResolvedInlineSubagent[] = [];
    for (const sub of bucket) {
      const norm = normalizeSubagentId(sub.id);
      if (!norm || renderedIds.has(norm)) continue;
      renderedIds.add(norm);
      entries.push(resolveInlineSubagentFromLive(sub));
    }
    return entries;
  };

  if (hasBranchOrigin && messages.length > 0 && !hasAnyBranchContext && !opts.hasMoreMessages) {
    pushDivider("top");
  }

  messages.forEach((msg, index) => {
    const isCtx = Boolean(msg.isBranchContext);
    const msgKeySuffix = msg.id || `${msg.stepIndex}-${index}`;
    if (hasBranchOrigin && sawBranchContext && !isCtx && !dividerInserted) {
      flushTools(`pre-${msgKeySuffix}`);
      pushDivider("boundary");
    }
    if (isCtx) sawBranchContext = true;

    if (!isSubagentView && !isCtx && firstVisibleStep !== null && firstVisibleStep < msg.stepIndex) {
      for (const step of anchoredStepsSorted) {
        if (step < firstVisibleStep) continue;
        if (step >= msg.stepIndex) break;
        const gapEntries = collectUnrenderedBucket(step);
        if (gapEntries.length > 0) {
          flushTools(`gap-${step}`);
          items.push({
            type: "subagent_group",
            key: `subagents-gap-${step}`,
            items: gapEntries,
          });
        }
      }
    }

    if (!isSubagentView && !isCtx) {
      const stepItems: ResolvedInlineSubagent[] = [];
      const stepSeen = new Set<string>();

      for (const spawnRef of msg.spawnedSubagents ?? []) {
        const norm = normalizeSubagentId(spawnRef.id);
        if (!norm || renderedIds.has(norm) || stepSeen.has(norm)) continue;
        stepSeen.add(norm);
        stepItems.push(
          resolveInlineSubagentFromRef(
            spawnRef.id,
            spawnRef.name,
            spawnRef.role ?? "",
            liveById.get(norm)
          )
        );
      }

      const bucket = anchoredByStep.get(msg.stepIndex);
      if (bucket) {
        for (const sub of bucket) {
          const norm = normalizeSubagentId(sub.id);
          if (!norm || renderedIds.has(norm) || stepSeen.has(norm)) continue;
          stepSeen.add(norm);
          stepItems.push(resolveInlineSubagentFromLive(sub));
        }
      }

      if (stepItems.length > 0) {
        if (isSubagentLaunchOnlyMessage(msg)) {
          flushTools(`pre-sub-${msgKeySuffix}`);
        } else if (isToolOnlyMessage(msg)) {
          pendingTools.push(msg);
          flushTools(`sub-${msgKeySuffix}`);
        } else {
          flushTools(msgKeySuffix);
          items.push({
            type: "message",
            key: msg.id || `msg-${msg.stepIndex}-${index}`,
            message: msg,
            index,
          });
        }
        items.push({
          type: "subagent_group",
          key: `subagents-${msgKeySuffix}`,
          items: stepItems,
        });
        for (const norm of stepSeen) {
          renderedIds.add(norm);
        }
        return;
      }
    }

    if (isToolOnlyMessage(msg)) {
      pendingTools.push(msg);
      return;
    }
    flushTools(msgKeySuffix);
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

  if (!isSubagentView) {
    if (lastVisibleStep !== null) {
      for (const step of anchoredStepsSorted) {
        if (step <= lastVisibleStep) continue;
        const tailEntries = collectUnrenderedBucket(step);
        if (tailEntries.length > 0) {
          items.push({
            type: "subagent_group",
            key: `subagents-tail-${step}`,
            items: tailEntries,
          });
        }
      }
    }

    const fallbackSubagents: SubagentInfo[] = [];
    for (const sub of sessionSubagents) {
      const norm = normalizeSubagentId(sub.id);
      if (!norm || renderedIds.has(norm)) continue;
      if (
        isSubagentActive(sub) ||
        sub.parentStepIndex === undefined ||
        sub.parentStepIndex === null ||
        firstVisibleStep === null
      ) {
        renderedIds.add(norm);
        fallbackSubagents.push(sub);
      }
    }
    if (fallbackSubagents.length > 0) {
      items.push({
        type: "subagents_fallback",
        key: "subagents-fallback",
        subagents: fallbackSubagents,
      });
    }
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

export function shouldAutoLoadOlder(
  scrollTop: number,
  scrollHeight: number,
  clientHeight: number,
  threshold = 220
): boolean {
  if (scrollHeight <= clientHeight + 24) return false;
  return Math.max(0, scrollTop) <= threshold;
}
