import type {
  ChatMessage,
  Session,
  SessionContextUsage,
} from "../types";

const ESTIMATED_IMAGE_ATTACHMENT_TOKENS = 256;

/**
 * Deterministic zero-dependency token estimate matching `agent-desk-core`:
 * ASCII ~4 chars/token, non-ASCII Unicode ~2 chars/token.
 */
export function estimateTextTokens(text: string): number {
  if (!text || text.trim().length === 0) {
    return 0;
  }
  let asciiChars = 0;
  let nonAsciiChars = 0;
  for (const ch of text) {
    const code = ch.codePointAt(0) ?? 0;
    if (code <= 0x7f) {
      asciiChars += 1;
    } else {
      nonAsciiChars += 1;
    }
  }
  return Math.ceil(asciiChars / 4) + Math.ceil(nonAsciiChars / 2);
}

/** Looks up a known model context window size (in tokens) by model name. */
export function lookupModelContextWindow(model: string): number | undefined {
  const lower = model.trim().toLowerCase();
  if (!lower) {
    return undefined;
  }
  if (lower.includes("gemini") || lower.includes("gpt-4.1")) {
    return 1_000_000;
  }
  if (lower.includes("gpt-5") || lower.includes("codex")) {
    return 400_000;
  }
  if (
    lower.includes("claude") ||
    lower.includes("o1") ||
    lower.includes("o3") ||
    lower.includes("o4")
  ) {
    return 200_000;
  }
  return undefined;
}

/** Estimates session context usage from normalized `ChatMessage` entries. */
export function estimateSessionContextUsage(
  messages: readonly ChatMessage[],
  model: string
): SessionContextUsage {
  let inputTokens = 0;
  let outputTokens = 0;
  let reasoningTokens = 0;

  for (const msg of messages) {
    const contentTokens = estimateTextTokens(msg.content);
    if (msg.role.toLowerCase() === "assistant") {
      outputTokens += contentTokens;
    } else {
      inputTokens += contentTokens;
    }

    if (msg.thinking) {
      reasoningTokens += estimateTextTokens(msg.thinking);
    }
    if (msg.toolName) {
      inputTokens += estimateTextTokens(msg.toolName);
    }
    if (msg.toolArgs) {
      inputTokens += estimateTextTokens(msg.toolArgs);
    }
    if (Array.isArray(msg.attachments)) {
      for (const att of msg.attachments) {
        inputTokens += estimateTextTokens(att.name);
        if (att.isImage) {
          inputTokens += ESTIMATED_IMAGE_ATTACHMENT_TOKENS;
        }
      }
    }
  }

  const trimmedModel = model.trim();
  const contextWindowLimit = trimmedModel
    ? lookupModelContextWindow(trimmedModel)
    : undefined;

  return {
    source: "estimated",
    inputTokens,
    outputTokens,
    reasoningTokens,
    cacheReadTokens: 0,
    totalTokens: inputTokens + outputTokens + reasoningTokens,
    ...(contextWindowLimit !== undefined ? { contextWindowLimit } : {}),
    ...(trimmedModel ? { model: trimmedModel } : {}),
  };
}

/** Resolves exact backend usage when present, otherwise falls back to estimation. */
export function resolveSessionContextUsage(
  session: Session,
  messages: readonly ChatMessage[]
): SessionContextUsage | null {
  if (session.contextUsage && session.contextUsage.totalTokens > 0) {
    return session.contextUsage;
  }
  if (messages.length === 0) {
    return null;
  }
  const estimated = estimateSessionContextUsage(messages, session.model);
  return estimated.totalTokens > 0 ? estimated : null;
}

function formatScaled(value: number, suffix: string): string {
  const fixed = value.toFixed(1);
  const trimmed = fixed.endsWith(".0") ? fixed.slice(0, -2) : fixed;
  return `${trimmed}${suffix}`;
}

/** Formats a token count compactly (e.g. `850`, `42.1k`, `200k`, `1.2M`). */
export function formatTokenCount(tokens: number): string {
  if (!Number.isFinite(tokens) || tokens <= 0) {
    return "0";
  }
  if (tokens < 1_000) {
    return `${Math.round(tokens)}`;
  }
  if (tokens < 1_000_000) {
    return formatScaled(tokens / 1_000, "k");
  }
  return formatScaled(tokens / 1_000_000, "M");
}

/** Formats a compact pill badge (`~42.1k / 200k` for estimated, `42.1k / 200k` for exact). */
export function formatContextUsageBadge(usage: SessionContextUsage): string {
  const prefix = usage.source === "estimated" ? "~" : "";
  const used = formatTokenCount(usage.totalTokens);
  if (
    typeof usage.contextWindowLimit === "number" &&
    usage.contextWindowLimit > 0
  ) {
    return `${prefix}${used} / ${formatTokenCount(usage.contextWindowLimit)}`;
  }
  return `${prefix}${used}`;
}

/** Formats a concise tooltip breakdown for a `SessionContextUsage` pill. */
export function formatContextUsageBreakdown(
  usage: SessionContextUsage
): string {
  const sourceLabel = usage.source === "exact" ? "Exact" : "Estimated";
  const lines = [
    `Context (${sourceLabel})`,
    `Input: ${formatTokenCount(usage.inputTokens)}`,
    `Output: ${formatTokenCount(usage.outputTokens)}`,
  ];
  if (usage.reasoningTokens > 0) {
    lines.push(`Reasoning: ${formatTokenCount(usage.reasoningTokens)}`);
  }
  if (usage.cacheReadTokens > 0) {
    lines.push(`Cache read: ${formatTokenCount(usage.cacheReadTokens)}`);
  }
  return lines.join("\n");
}
