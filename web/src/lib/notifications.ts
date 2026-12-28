import {
  sessionDisplayTitle,
  type PendingPermissionInfo,
  type Session,
} from "../types.ts";
import type { VoiceEvent } from "./voiceEvents.ts";

export * from "./notificationCenter.ts";

export type ToastKind = "done" | "warn" | "error";

export interface ToastNotice {
  id: string;
  kind: ToastKind;
  sessionId: string;
  subagentId?: string;
  projectName: string;
  title: string;
  message: string;
}

/** Window (30 minutes) during which a completed session stays highlighted as recently finished. */
export const RECENTLY_FINISHED_WINDOW_MS = 30 * 60 * 1000;

/** Strips common Markdown formatting to build a clean 1-2 line preview string. */
export function stripMarkdownPreview(raw: string, maxLen = 160): string {
  const input = (raw || "").trim();
  if (!input) return "";

  let cleaned = input
    // Remove fenced code blocks, preserving nothing bulky
    .replace(/```[\s\S]*?```/g, " ")
    // Replace markdown links [label](url) -> label
    .replace(/\[([^\]]+)\]\((?:[^)]+)\)/g, "$1")
    // Strip inline code backticks
    .replace(/`([^`]+)`/g, "$1")
    // Strip headings, blockquotes, list bullets at start of lines
    .replace(/^[ \t]*(?:#{1,6}\s+|>\s+|[-*+]\s+|\d+\.\s+)/gm, "")
    // Strip bold/italic/strikethrough markers
    .replace(/(\*\*|__|~~|\*|_)/g, "")
    // Collapse whitespace & newlines
    .replace(/\s+/g, " ")
    .trim();

  if (maxLen > 1 && cleaned.length > maxLen) {
    cleaned = `${cleaned.slice(0, maxLen - 1).trimEnd()}…`;
  }
  return cleaned;
}

export function toastDurationMs(kind: ToastKind): number {
  return kind === "done" ? 6000 : 7500;
}

function fallbackProjectName(
  explicit: string,
  session?: Session | null
): string {
  const trimmed = explicit.trim();
  if (trimmed) return trimmed;
  const fromSession = session?.projectName?.trim();
  if (fromSession) return fromSession;
  const fromPath = session?.workspacePath
    ?.split("/")
    .filter(Boolean)
    .pop()
    ?.trim();
  return fromPath || "Agent Desk";
}

export function toastFromVoiceEvent(
  event: VoiceEvent,
  sessions: Session[],
  permissions: PendingPermissionInfo[]
): ToastNotice {
  const session = sessions.find((s) => s.id === event.sessionId) ?? null;
  const projectName = fallbackProjectName(event.projectName, session);
  const baseTitle = session ? sessionDisplayTitle(session) : projectName;

  if (event.kind === "permission") {
    const matchedPerm = permissions.find((p) => p.id === event.permissionId);
    const subLabel = matchedPerm?.subagentName?.trim();
    const title = subLabel ? `${baseTitle} · ${subLabel}` : baseTitle;
    const message =
      stripMarkdownPreview(matchedPerm?.summary ?? "", 160) ||
      "Waiting for you to approve or reject a command.";
    return {
      id: `toast-${event.dedupeKey}`,
      kind: "warn",
      sessionId: event.sessionId,
      subagentId: event.subagentId,
      projectName,
      title,
      message,
    };
  }

  if (event.kind === "error") {
    const message =
      stripMarkdownPreview(event.summary || session?.summary || "", 160) ||
      "Session encountered an error while processing.";
    return {
      id: `toast-${event.dedupeKey}`,
      kind: "error",
      sessionId: event.sessionId,
      subagentId: event.subagentId,
      projectName,
      title: baseTitle,
      message,
    };
  }

  const rawBody =
    event.assistantText?.trim() ||
    event.summary?.trim() ||
    session?.summary?.trim() ||
    "";
  const message =
    stripMarkdownPreview(rawBody, 160) || "Session has finished responding.";

  return {
    id: `toast-${event.dedupeKey}`,
    kind: "done",
    sessionId: event.sessionId,
    subagentId: event.subagentId,
    projectName,
    title: baseTitle,
    message,
  };
}

export function isRecentlyFinishedSession(
  session: Session,
  nowMs: number,
  unreadCompletedIds?: ReadonlySet<string>,
  windowMs = RECENTLY_FINISHED_WINDOW_MS
): boolean {
  if (session.status !== "idle") return false;
  if (unreadCompletedIds?.has(session.id)) return true;
  if (typeof session.lastCompletedAt !== "number" || session.lastCompletedAt <= 0) {
    return false;
  }
  const age = nowMs - session.lastCompletedAt;
  return age >= 0 && age <= windowMs;
}
