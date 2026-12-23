import type {
  AskQuestionAnswer,
  AskQuestionItem,
  ChatMessage,
  PendingPermissionInfo,
} from "../types";

export interface QuestionStepDraft {
  selectedOptions: string[];
  customText: string;
}

export interface QuestionWizardDraft {
  stepIndex: number;
  answers: Record<number, QuestionStepDraft>;
}

const RECOMMENDED_MARKERS = [
  "(recommended)",
  "(khuyên dùng)",
  "(đề xuất)",
] as const;

function normalizeOption(opt: unknown): string | null {
  if (typeof opt === "string") {
    const trimmed = opt.trim();
    return trimmed.length > 0 ? trimmed : null;
  }
  if (opt && typeof opt === "object") {
    const record = opt as Record<string, unknown>;
    if (typeof record.text === "string" && record.text.trim().length > 0) {
      return record.text.trim();
    }
    if (typeof record.label === "string" && record.label.trim().length > 0) {
      return record.label.trim();
    }
  }
  return null;
}

function normalizeQuestionItem(raw: unknown): AskQuestionItem | null {
  if (!raw || typeof raw !== "object") return null;
  const obj = raw as Record<string, unknown>;
  const question = typeof obj.question === "string" ? obj.question.trim() : "";
  if (!question) return null;

  const rawOptions = Array.isArray(obj.options) ? obj.options : [];
  const options: string[] = [];
  for (const item of rawOptions) {
    const normalized = normalizeOption(item);
    if (normalized) {
      options.push(normalized);
    }
  }

  const isMultiSelect = Boolean(obj.isMultiSelect ?? obj.is_multi_select);
  return {
    question,
    options,
    isMultiSelect,
  };
}

export function parseQuestionsList(raw: unknown): AskQuestionItem[] {
  if (raw === null || raw === undefined) return [];

  let current: unknown = raw;
  let layersRemaining = 2;
  let extractedQuestionsKey = false;

  while (!Array.isArray(current)) {
    if (typeof current === "string") {
      if (layersRemaining <= 0) return [];
      layersRemaining -= 1;
      const trimmed = current.trim();
      if (!trimmed) return [];
      try {
        current = JSON.parse(trimmed) as unknown;
      } catch {
        return [];
      }
      continue;
    }

    if (current && typeof current === "object" && !extractedQuestionsKey) {
      extractedQuestionsKey = true;
      const record = current as Record<string, unknown>;
      if (!("questions" in record) || record.questions === undefined) {
        return [];
      }
      current = record.questions;
      continue;
    }

    return [];
  }

  const out: AskQuestionItem[] = [];
  for (const item of current) {
    const parsed = normalizeQuestionItem(item);
    if (parsed) {
      out.push(parsed);
    }
  }
  return out;
}

export function extractQuestionsFromPermission(
  perm: PendingPermissionInfo
): AskQuestionItem[] {
  if (Array.isArray(perm.questions) && perm.questions.length > 0) {
    const normalized: AskQuestionItem[] = [];
    for (const item of perm.questions) {
      const parsed = normalizeQuestionItem(item);
      if (parsed) {
        normalized.push(parsed);
      }
    }
    if (normalized.length > 0) {
      return normalized;
    }
  }

  const trimmedArgs = typeof perm.argsJson === "string" ? perm.argsJson.trim() : "";
  if (trimmedArgs.length > 0) {
    try {
      const parsedArgs = JSON.parse(trimmedArgs) as unknown;
      const fromArgs = parseQuestionsList(parsedArgs);
      if (fromArgs.length > 0) {
        return fromArgs;
      }
    } catch {
      // Ignore malformed argsJson.
    }
  }

  return [];
}

/**
 * Extracts structured question items from an assistant ChatMessage
 * (`ask_question` / `user_question` tool args or raw JSON array in content),
 * matching Go's `extractQuestionsFromMessage`.
 */
export function extractQuestionsFromMessage(
  msg: ChatMessage
): AskQuestionItem[] | null {
  if (String(msg.role || "").trim().toLowerCase() !== "assistant") {
    return null;
  }
  const toolLower = String(msg.toolName || "").trim().toLowerCase();
  if (
    (toolLower === "ask_question" || toolLower === "user_question") &&
    msg.toolArgs &&
    msg.toolArgs.trim().length > 0
  ) {
    const fromArgs = parseQuestionsList(msg.toolArgs);
    if (fromArgs.length > 0) return fromArgs;
  }
  const trimmed = String(msg.content || "").trim();
  if (trimmed.startsWith("[") && trimmed.endsWith("]")) {
    const fromContent = parseQuestionsList(trimmed);
    if (fromContent.length > 0) return fromContent;
  }
  return null;
}

export function splitRecommendedOption(option: string): {
  isRecommended: boolean;
  label: string;
} {
  const trimmed = option.trim();
  if (!trimmed) {
    return { isRecommended: false, label: "" };
  }

  const lower = trimmed.toLowerCase();
  const isRecommended = RECOMMENDED_MARKERS.some((marker) =>
    lower.includes(marker)
  );
  if (!isRecommended) {
    return { isRecommended: false, label: trimmed };
  }

  for (const prefix of RECOMMENDED_MARKERS) {
    if (trimmed.slice(0, prefix.length).toLowerCase() === prefix) {
      const rest = trimmed.slice(prefix.length).trim();
      return {
        isRecommended: true,
        label: rest.length > 0 ? rest : trimmed,
      };
    }
  }

  return { isRecommended: true, label: trimmed };
}

export function isStepAnswered(step?: QuestionStepDraft): boolean {
  if (!step) return false;
  const hasSelected =
    Array.isArray(step.selectedOptions) &&
    step.selectedOptions.some((opt) => opt.trim().length > 0);
  const hasCustom =
    typeof step.customText === "string" && step.customText.trim().length > 0;
  return hasSelected || hasCustom;
}

export function buildQuestionAnswers(
  questions: AskQuestionItem[],
  draft?: QuestionWizardDraft
): AskQuestionAnswer[] {
  return questions.map((item, idx) => {
    const step = draft?.answers?.[idx];
    const selectedOptions = (step?.selectedOptions ?? []).filter(
      (opt) => opt.trim().length > 0
    );
    const customText = (step?.customText ?? "").trim();
    const skipped = selectedOptions.length === 0 && customText.length === 0;
    return {
      question: item.question,
      selectedOptions,
      customText,
      skipped,
    };
  });
}

function formatAnswerValue(ans: AskQuestionAnswer): string | null {
  const opts = (ans.selectedOptions ?? [])
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
  const custom = (ans.customText ?? "").trim();

  if (opts.length > 0 && custom.length > 0) {
    return `${opts.join(", ")} (${custom})`;
  }
  if (opts.length > 0) {
    return opts.join(", ");
  }
  if (custom.length > 0) {
    return custom;
  }
  return null;
}

export function formatAnswerSummary(answers: AskQuestionAnswer[]): string {
  const parts: string[] = [];
  for (const ans of answers) {
    if (ans.skipped) continue;
    const val = formatAnswerValue(ans);
    if (!val) continue;
    const q = (ans.question ?? "").trim();
    if (q.length > 0 && answers.length > 1) {
      parts.push(`${q}: ${val}`);
    } else {
      parts.push(val);
    }
  }
  return parts.join(" | ");
}
