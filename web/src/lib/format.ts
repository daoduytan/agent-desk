import type { ChatMessage } from "../types.ts";

export function formatTime(epochMs: number): string {
  if (!epochMs || epochMs <= 0) return "";
  return new Date(epochMs).toLocaleTimeString("vi-VN", {
    hour: "2-digit",
    minute: "2-digit",
  });
}

export function formatJsonPretty(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed || trimmed === "{}") return "";
  try {
    return JSON.stringify(JSON.parse(trimmed), null, 2);
  } catch {
    return trimmed;
  }
}

export function mergeMessages(
  older: ChatMessage[],
  current: ChatMessage[]
): ChatMessage[] {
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

/**
 * Merges a freshly fetched tail page with previously loaded messages while
 * preserving any older pages the user already fetched via "Load older".
 */
export function mergeTailMessages(
  prev: ChatMessage[],
  prevHasMore: boolean,
  prevNextBeforeStep: number | null,
  freshTail: ChatMessage[],
  freshHasMore: boolean,
  freshNextBeforeStep: number | null
): {
  messages: ChatMessage[];
  hasMore: boolean;
  nextBeforeStep: number | null;
} {
  if (prev.length === 0 || freshTail.length === 0) {
    return {
      messages: freshTail,
      hasMore: freshHasMore,
      nextBeforeStep: freshNextBeforeStep,
    };
  }

  const freshFirstStep = freshTail[0].stepIndex;
  const keptOlder = prev.filter((msg) => msg.stepIndex < freshFirstStep);
  if (keptOlder.length === 0) {
    return {
      messages: freshTail,
      hasMore: freshHasMore,
      nextBeforeStep: freshNextBeforeStep,
    };
  }

  return {
    messages: mergeMessages(keptOlder, freshTail),
    hasMore: prevHasMore,
    nextBeforeStep: prevNextBeforeStep,
  };
}
