import type { ChatMessage, PendingPermissionInfo, Session } from "../types.ts";
import { extractQuestionsFromPermission, splitRecommendedOption } from "./questions.ts";
import type { VoiceCompletionVerbosity, VoiceLang } from "./voiceSettings.ts";

export type VoiceConfirmationKind =
  | "approved"
  | "denied"
  | "selected_option"
  | "custom_answer"
  | "submitted";

export const TEST_VOICE_SAMPLES: Record<VoiceLang, string> = {
  "vi-VN": "Xin chào, chế độ giọng nói đã sẵn sàng.",
  "en-US": "Hello, voice mode is ready.",
};

interface LocalizedTemplates {
  codeOnlyFallback: string;
  moreDetailsCue: string;
  donePrefix: (project: string) => string;
  completionCount: (count: number, projects: string[]) => string;
  questionPrefix: (project: string) => string;
  optionLabel: (num: number) => string;
  moreOptions: string;
  toolApproval: (project: string) => string;
  errorAnnouncement: (shortSummary: string, project: string) => string;
  confirmation: (
    kind: VoiceConfirmationKind,
    detail?: { optionNumber?: number; waitForConfirm?: boolean }
  ) => string;
}

const TEMPLATES: Record<VoiceLang, LocalizedTemplates> = {
  "vi-VN": {
    codeOnlyFallback: "Agent đã gửi đoạn mã trên màn hình.",
    moreDetailsCue: "Chi tiết xem thêm trên màn hình.",
    donePrefix: (project) => (project ? `Dự án ${project} đã xong.` : "Đã xong."),
    completionCount: (count, projects) => {
      if (projects.length === 1) {
        return count === 1
          ? `Dự án ${projects[0]} đã xong.`
          : `Dự án ${projects[0]} có ${count} phiên đã xong.`;
      }
      if (projects.length === 2) {
        return count === 2
          ? `Dự án ${projects[0]} và ${projects[1]} đã xong.`
          : `Dự án ${projects[0]} và ${projects[1]} có ${count} phiên đã xong.`;
      }
      if (projects.length >= 3) {
        return `Có ${count} phiên đã xong ở ${projects[0]}, ${projects[1]} và các dự án khác.`;
      }
      return `Có ${count} phiên đã xong.`;
    },
    questionPrefix: (project) => (project ? `Dự án ${project} có câu hỏi:` : "Agent có câu hỏi:"),
    optionLabel: (num) => `Phương án ${num}:`,
    moreOptions: "và các lựa chọn khác trên màn hình.",
    toolApproval: (project) =>
      project ? `Dự án ${project} có yêu cầu cần duyệt.` : "Có yêu cầu cần duyệt.",
    errorAnnouncement: (shortSummary, project) => {
      const subject = project ? `Dự án ${project}` : "Phiên";
      return shortSummary
        ? `${subject} đang gặp lỗi: ${ensureTerminalPunctuation(shortSummary)}`
        : `${subject} đang gặp lỗi.`;
    },
    confirmation: (kind, detail) => {
      const waitCue = detail?.waitForConfirm ? " Nói gửi để xác nhận." : "";
      switch (kind) {
        case "approved":
          return "Đã duyệt.";
        case "denied":
          return "Đã bỏ qua.";
        case "selected_option":
          return `${detail?.optionNumber ? `Đã chọn phương án ${detail.optionNumber}.` : "Đã chọn phương án."}${waitCue}`;
        case "custom_answer":
          return `Đã điền câu trả lời.${waitCue}`;
        case "submitted":
          return "Đã gửi.";
      }
    },
  },
  "en-US": {
    codeOnlyFallback: "The agent sent code on screen.",
    moreDetailsCue: "See more details on screen.",
    donePrefix: (project) => (project ? `Project ${project} is done.` : "Done."),
    completionCount: (count, projects) => {
      if (projects.length === 1) {
        return count === 1
          ? `Project ${projects[0]} has finished.`
          : `Project ${projects[0]} has ${count} finished sessions.`;
      }
      if (projects.length === 2) {
        return count === 2
          ? `Projects ${projects[0]} and ${projects[1]} have finished.`
          : `Projects ${projects[0]} and ${projects[1]} have ${count} finished sessions.`;
      }
      if (projects.length >= 3) {
        return `${count} sessions have finished in ${projects[0]}, ${projects[1]}, and other projects.`;
      }
      return `${count} ${count === 1 ? "session has" : "sessions have"} finished.`;
    },
    questionPrefix: (project) =>
      project ? `Project ${project} has a question:` : "Agent has a question:",
    optionLabel: (num) => `Option ${num}:`,
    moreOptions: "and more options on screen.",
    toolApproval: (project) =>
      project ? `Project ${project} requires approval.` : "Approval required.",
    errorAnnouncement: (shortSummary, project) => {
      const subject = project ? `Project ${project}` : "Session";
      return shortSummary
        ? `${subject} encountered an error: ${ensureTerminalPunctuation(shortSummary)}`
        : `${subject} encountered an error.`;
    },
    confirmation: (kind, detail) => {
      const waitCue = detail?.waitForConfirm ? " Say submit to confirm." : "";
      switch (kind) {
        case "approved":
          return "Approved.";
        case "denied":
          return "Skipped.";
        case "selected_option":
          return `${detail?.optionNumber ? `Selected option ${detail.optionNumber}.` : "Selected option."}${waitCue}`;
        case "custom_answer":
          return `Filled custom answer.${waitCue}`;
        case "submitted":
          return "Submitted.";
      }
    },
  },
};

function getTemplates(lang: VoiceLang = "vi-VN"): LocalizedTemplates {
  return TEMPLATES[lang] ?? TEMPLATES["vi-VN"];
}

function ensureTerminalPunctuation(text: string): string {
  const trimmed = text.trim();
  if (!trimmed) return "";
  return /[.!?…]$/.test(trimmed) ? trimmed : `${trimmed}.`;
}

function truncateInline(text: string, maxChars: number): string {
  const trimmed = text.trim();
  if (trimmed.length <= maxChars) return trimmed;
  const sliced = trimmed.slice(0, maxChars);
  const lastSpace = sliced.lastIndexOf(" ");
  const cut = lastSpace > Math.floor(maxChars * 0.5) ? sliced.slice(0, lastSpace) : sliced;
  return cut.replace(/[,;:\s]+$/, "").trim();
}

export function formatProjectNameForSpeech(projectName?: string): string {
  const raw = (projectName ?? "").trim();
  if (!raw || raw.toLowerCase() === "project") return "";
  const cleaned = raw.replace(/[-_/\\]+/g, " ").replace(/\s+/g, " ").trim();
  if (!cleaned || cleaned.toLowerCase() === "project") return "";
  return truncateInline(cleaned, 40);
}

function simplifyPathToken(token: string): string {
  if (!token.includes("/") && !token.includes("\\")) return token;
  const stripped = token.replace(/[\\/]+$/, "");
  const parts = stripped.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? token;
}

function simplifyInlineCode(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";
  if (!/\s/.test(trimmed)) {
    if (trimmed.includes("/") || trimmed.includes("\\")) {
      return simplifyPathToken(trimmed);
    }
    return trimmed.length > 40 ? "" : trimmed;
  }
  if (trimmed.includes("/") || trimmed.includes("\\")) {
    return trimmed.split(/\s+/).map(simplifyPathToken).join(" ");
  }
  return trimmed;
}

function truncateAtSentenceBoundary(text: string, maxChars: number, cue: string): string {
  if (text.length <= maxChars) return text;
  const windowText = text.slice(0, maxChars);
  let lastEnd = -1;
  const re = /[.!?;…](?=\s|$)/g;
  let match: RegExpExecArray | null;
  while ((match = re.exec(windowText)) !== null) {
    lastEnd = match.index + 1;
  }

  let head: string;
  if (lastEnd > 0) {
    head = windowText.slice(0, lastEnd).trim();
  } else {
    const lastSpace = windowText.lastIndexOf(" ");
    const rawCut =
      lastSpace > Math.floor(maxChars * 0.4) ? windowText.slice(0, lastSpace) : windowText;
    head = ensureTerminalPunctuation(rawCut.replace(/[,;:\s]+$/, ""));
  }

  if (!cue) return head;
  return head ? `${head} ${cue}` : cue;
}

function isQuestionPermission(permission: PendingPermissionInfo): boolean {
  const normalizedTool = (permission.toolName ?? "").trim().toLowerCase();
  return (
    normalizedTool === "ask_question" ||
    normalizedTool === "user_question" ||
    Boolean(permission.questions && permission.questions.length > 0)
  );
}

export function sanitizeForSpeech(
  markdown: string,
  opts?: { maxChars?: number; lang?: VoiceLang; appendMoreCue?: boolean }
): string {
  const lang = opts?.lang ?? "vi-VN";
  const t = getTemplates(lang);
  if (!markdown || !markdown.trim()) return "";

  let hadCodeBlock = false;
  let text = markdown.replace(/```[\s\S]*?(?:```|$)/g, () => {
    hadCodeBlock = true;
    return "\n";
  });
  text = text.replace(/~~~[\s\S]*?(?:~~~|$)/g, () => {
    hadCodeBlock = true;
    return "\n";
  });

  text = text.replace(/^\s*\|.*\|\s*$/gm, "\n");
  text = text.replace(/^\s*([-*_])(?:\s*\1){2,}\s*$/gm, "\n");
  text = text.replace(/<[^>]+>/g, " ");
  text = text.replace(/!\[([^\]]*)\]\([^)]*\)/g, "$1");
  text = text.replace(/\[([^\]]+)\]\([^)]*\)/g, "$1");
  text = text.replace(/https?:\/\/[^\s)>\]"'`]+/gi, "");
  text = text.replace(/`([^`\n]*)`/g, (_m, code: string) => simplifyInlineCode(code));

  const lines = text.split(/\r?\n/).map((line) => {
    let cleaned = line.trim();
    if (!cleaned) return "";
    const isStructuredLine = /^(?:#{1,6}\s+|>\s*|[-*+]\s+|\d+[.)]\s+)/.test(cleaned);
    cleaned = cleaned
      .replace(/^#{1,6}\s+/, "")
      .replace(/^>+\s?/, "")
      .replace(/^(?:[-*+]|\d+[.)])\s+/, "");

    cleaned = cleaned
      .replace(/~~([^~\n]+)~~/g, "$1")
      .replace(/\*\*([^*\n]+)\*\*/g, "$1")
      .replace(/(^|[^\p{L}\p{N}_])__([^_\n]+)__(?=[^\p{L}\p{N}_]|$)/gu, "$1$2")
      .replace(/(^|[^\p{L}\p{N}_])\*([^*\n]+)\*(?=[^\p{L}\p{N}_]|$)/gu, "$1$2")
      .replace(/(^|[^\p{L}\p{N}_])_([^_\n]+)_(?=[^\p{L}\p{N}_]|$)/gu, "$1$2");

    cleaned = cleaned.replace(/\s+/g, " ").replace(/\s+([.,!?;:])/g, "$1").trim();
    if (!cleaned) return "";
    return isStructuredLine ? ensureTerminalPunctuation(cleaned) : cleaned;
  });

  const joined = lines
    .filter(Boolean)
    .join(" ")
    .replace(/\s+/g, " ")
    .replace(/\s+([.,!?;:])/g, "$1")
    .trim();

  if (!joined) {
    return hadCodeBlock ? t.codeOnlyFallback : "";
  }

  if (opts?.maxChars !== undefined && opts.maxChars > 0) {
    const cue = opts.appendMoreCue === false ? "" : t.moreDetailsCue;
    return truncateAtSentenceBoundary(joined, opts.maxChars, cue);
  }
  return joined;
}

function packWithinLimit(
  items: string[],
  limit: number,
  splitOversized?: (item: string, maxLen: number) => string[]
): string[] {
  const chunks: string[] = [];
  let current = "";

  for (const item of items) {
    if (item.length > limit) {
      if (current) {
        chunks.push(current);
        current = "";
      }
      if (splitOversized) {
        chunks.push(...splitOversized(item, limit));
      } else {
        for (let i = 0; i < item.length; i += limit) {
          chunks.push(item.slice(i, i + limit));
        }
      }
      continue;
    }

    const candidate = current ? `${current} ${item}` : item;
    if (candidate.length <= limit) {
      current = candidate;
    } else {
      if (current) chunks.push(current);
      current = item;
    }
  }

  if (current) chunks.push(current);
  return chunks;
}

export function splitSpeechChunks(text: string, maxChunkChars = 180): string[] {
  const trimmed = text.trim();
  if (!trimmed) return [];
  const limit = Math.max(1, Math.floor(maxChunkChars));
  const rawSegments = trimmed
    .split(/(?<=[.!?;:…])\s+|\n+/)
    .map((s) => s.trim())
    .filter(Boolean);
  return packWithinLimit(rawSegments, limit, (segment, maxLen) =>
    packWithinLimit(segment.split(/\s+/).filter(Boolean), maxLen)
  );
}

export function buildCompletionAnnouncement(
  session: Pick<Session, "projectName" | "summary">,
  lastAssistantMessage: Pick<ChatMessage, "content"> | null | undefined,
  lang: VoiceLang = "vi-VN",
  verbosity: VoiceCompletionVerbosity = "short"
): string {
  const t = getTemplates(lang);
  const project = formatProjectNameForSpeech(session.projectName);
  const prefix = t.donePrefix(project);
  if (verbosity === "short") return prefix;

  const maxChars = verbosity === "brief" ? 160 : 450;
  const appendMoreCue = verbosity === "full";
  const reply = lastAssistantMessage?.content
    ? sanitizeForSpeech(lastAssistantMessage.content, { maxChars, lang, appendMoreCue })
    : "";
  const body =
    reply || sanitizeForSpeech(session.summary || "", { maxChars, lang, appendMoreCue });
  return body ? `${prefix} ${body}` : prefix;
}

export function buildCompletionCountAnnouncement(
  count: number,
  lang: VoiceLang = "vi-VN",
  projectNames?: string[]
): string {
  const uniqueProjects: string[] = [];
  const seen = new Set<string>();
  for (const name of projectNames ?? []) {
    const cleaned = formatProjectNameForSpeech(name);
    const key = cleaned.toLowerCase();
    if (cleaned && !seen.has(key)) {
      seen.add(key);
      uniqueProjects.push(cleaned);
    }
  }
  return getTemplates(lang).completionCount(count, uniqueProjects);
}

export function buildPermissionAnnouncement(
  permission: PendingPermissionInfo,
  stepIndex = 0,
  lang: VoiceLang = "vi-VN",
  projectName?: string
): string {
  const t = getTemplates(lang);
  const project = formatProjectNameForSpeech(projectName);

  if (isQuestionPermission(permission)) {
    const questions = extractQuestionsFromPermission(permission);
    if (questions.length > 0) {
      const safeStep = Number.isFinite(stepIndex) ? Math.trunc(stepIndex) : 0;
      const idx = Math.min(Math.max(0, safeStep), questions.length - 1);
      const current = questions[idx];
      const rawQuestion = (current.question || "").trim();
      const questionText = sanitizeForSpeech(rawQuestion, { lang }) || rawQuestion;
      const parts: string[] = [
        `${t.questionPrefix(project)} ${ensureTerminalPunctuation(questionText)}`,
      ];

      const options = current.options ?? [];
      options.slice(0, 4).forEach((opt, optIdx) => {
        const { label } = splitRecommendedOption(opt);
        const cleanLabel = sanitizeForSpeech(label, { lang }) || label.trim();
        parts.push(`${t.optionLabel(optIdx + 1)} ${ensureTerminalPunctuation(cleanLabel)}`);
      });

      if (options.length > 4) {
        parts.push(t.moreOptions);
      }
      return parts.join(" ").trim();
    }
  }

  return t.toolApproval(project);
}

export function buildErrorAnnouncement(
  session: Pick<Session, "summary"> & { projectName?: string },
  lang: VoiceLang = "vi-VN"
): string {
  const t = getTemplates(lang);
  const project = formatProjectNameForSpeech(session.projectName);
  const sanitized = sanitizeForSpeech(session.summary || "", { lang });
  const shortSummary = truncateInline(sanitized, 120);
  return t.errorAnnouncement(shortSummary, project);
}

export function buildCommandConfirmation(
  kind: VoiceConfirmationKind,
  lang: VoiceLang = "vi-VN",
  detail?: { optionNumber?: number; waitForConfirm?: boolean }
): string {
  return getTemplates(lang).confirmation(kind, detail);
}
