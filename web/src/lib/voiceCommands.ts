import type { PendingPermissionInfo } from "../types.ts";
import { extractQuestionsFromPermission, splitRecommendedOption } from "./questions.ts";

export type VoiceCommandResult =
  | { type: "stop_speaking" }
  | { type: "replay" }
  | { type: "approve_permission"; permissionId: string }
  | { type: "deny_permission"; permissionId: string }
  | { type: "select_option"; permissionId: string; optionIndex: number }
  | { type: "submit_question"; permissionId: string }
  | { type: "custom_answer"; permissionId: string; text: string }
  | { type: "ambiguous_permission"; text: string }
  | { type: "dictate_prompt"; text: string };

export interface ParseVoiceCommandContext {
  inlinePermissions: PendingPermissionInfo[];
  questionStepIndex?: number;
}

const MAX_COMMAND_WORDS = 4;

const STOP_SPEAKING_PHRASES = new Set([
  "dung doc",
  "tat tieng",
  "im lang",
  "stop speaking",
]);

const REPLAY_PHRASES = new Set(["doc lai", "nhac lai", "repeat"]);

const TOOL_APPROVE_PHRASES = new Set([
  "duyet",
  "duyet ngay",
  "dong y",
  "chap nhan",
  "cho phep",
  "xac nhan",
  "ok",
  "okay",
  "approve",
  "allow",
  "yes",
]);

const TOOL_DENY_PHRASES = new Set([
  "bo qua",
  "tu choi",
  "khong duyet",
  "huy",
  "skip",
  "deny",
  "reject",
  "no",
]);

const QUESTION_DENY_PHRASES = new Set(["bo qua", "huy", "skip"]);

const QUESTION_SUBMIT_PHRASES = new Set([
  "gui",
  "tiep theo",
  "xac nhan",
  "xong",
  "next",
  "submit",
]);

const RECOMMENDED_PHRASES = new Set([
  "chon de xuat",
  "de xuat",
  "recommended",
  "choose recommended",
  "select recommended",
]);

const OPTION_PREFIXES = new Set([
  "chon",
  "phuong an",
  "so",
  "lua chon",
  "chon phuong an",
  "chon so",
  "chon lua chon",
  "option",
  "choose",
  "select",
  "choose option",
  "select option",
]);

const OPTION_NUMBER_MAP: Record<string, number> = {
  "1": 1,
  "2": 2,
  "3": 3,
  "4": 4,
  "5": 5,
  "6": 6,
  "7": 7,
  "8": 8,
  "9": 9,
  mot: 1,
  hai: 2,
  ba: 3,
  bon: 4,
  tu: 4,
  nam: 5,
  one: 1,
  two: 2,
  three: 3,
  four: 4,
  five: 5,
};

function normalizeCommandText(text: string): string {
  return text
    .normalize("NFD")
    .replace(/[\u0300-\u036f]/g, "")
    .replace(/[đĐ]/g, "d")
    .toLowerCase()
    .replace(/[^\p{L}\p{N}\s]+/gu, " ")
    .replace(/\s+/g, " ")
    .trim();
}

function parseOptionNumber(normalized: string): number | null {
  if (!normalized) return null;
  if (normalized in OPTION_NUMBER_MAP) {
    return OPTION_NUMBER_MAP[normalized];
  }
  const parts = normalized.split(" ");
  if (parts.length < 2) return null;
  const last = parts[parts.length - 1];
  if (!(last in OPTION_NUMBER_MAP)) return null;
  const prefix = parts.slice(0, -1).join(" ");
  return OPTION_PREFIXES.has(prefix) ? OPTION_NUMBER_MAP[last] : null;
}

function isQuestionPermission(permission: PendingPermissionInfo): boolean {
  const normalizedTool = (permission.toolName ?? "").trim().toLowerCase();
  const isQuestion =
    normalizedTool === "ask_question" ||
    normalizedTool === "user_question" ||
    Boolean(permission.questions && permission.questions.length > 0);
  return isQuestion && extractQuestionsFromPermission(permission).length > 0;
}

function isAnyPermissionCommand(normalized: string): boolean {
  return (
    TOOL_APPROVE_PHRASES.has(normalized) ||
    TOOL_DENY_PHRASES.has(normalized) ||
    QUESTION_SUBMIT_PHRASES.has(normalized) ||
    RECOMMENDED_PHRASES.has(normalized) ||
    parseOptionNumber(normalized) !== null
  );
}

function parseQuestionCommand(
  permission: PendingPermissionInfo,
  normalized: string,
  rawText: string,
  isShort: boolean,
  questionStepIndex?: number
): VoiceCommandResult {
  if (isShort) {
    if (QUESTION_DENY_PHRASES.has(normalized)) {
      return { type: "deny_permission", permissionId: permission.id };
    }
    if (QUESTION_SUBMIT_PHRASES.has(normalized)) {
      return { type: "submit_question", permissionId: permission.id };
    }

    const questions = extractQuestionsFromPermission(permission);
    const total = Math.max(1, questions.length);
    const rawStep = Number.isFinite(questionStepIndex) ? Math.trunc(questionStepIndex!) : 0;
    const stepIndex = Math.min(Math.max(0, rawStep), total - 1);
    const options = questions[stepIndex]?.options ?? [];

    if (RECOMMENDED_PHRASES.has(normalized)) {
      const recIndex = options.findIndex((opt) => splitRecommendedOption(opt).isRecommended);
      if (recIndex >= 0) {
        return {
          type: "select_option",
          permissionId: permission.id,
          optionIndex: recIndex,
        };
      }
    }

    const optionOneBased = parseOptionNumber(normalized);
    if (optionOneBased !== null && optionOneBased >= 1 && optionOneBased <= options.length) {
      return {
        type: "select_option",
        permissionId: permission.id,
        optionIndex: optionOneBased - 1,
      };
    }
  }

  return { type: "custom_answer", permissionId: permission.id, text: rawText };
}

export function parseVoiceCommand(
  transcript: string,
  context: ParseVoiceCommandContext
): VoiceCommandResult {
  const rawText = transcript.trim();
  if (!rawText) {
    return { type: "dictate_prompt", text: "" };
  }

  const normalized = normalizeCommandText(rawText);
  const words = normalized ? normalized.split(" ") : [];
  const isShort = words.length > 0 && words.length <= MAX_COMMAND_WORDS;

  if (isShort) {
    if (STOP_SPEAKING_PHRASES.has(normalized)) {
      return { type: "stop_speaking" };
    }
    if (REPLAY_PHRASES.has(normalized)) {
      return { type: "replay" };
    }
  }

  const perms = context.inlinePermissions;
  if (perms.length > 1) {
    if (isShort && isAnyPermissionCommand(normalized)) {
      return { type: "ambiguous_permission", text: rawText };
    }
    return { type: "dictate_prompt", text: rawText };
  }

  if (perms.length === 1) {
    const target = perms[0];
    if (isQuestionPermission(target)) {
      return parseQuestionCommand(
        target,
        normalized,
        rawText,
        isShort,
        context.questionStepIndex
      );
    }
    if (isShort) {
      if (TOOL_APPROVE_PHRASES.has(normalized)) {
        return { type: "approve_permission", permissionId: target.id };
      }
      if (TOOL_DENY_PHRASES.has(normalized)) {
        return { type: "deny_permission", permissionId: target.id };
      }
      const actionNum = parseOptionNumber(normalized);
      if (actionNum === 1) {
        return { type: "approve_permission", permissionId: target.id };
      }
      if (actionNum === 2) {
        return { type: "deny_permission", permissionId: target.id };
      }
    }
  }

  return { type: "dictate_prompt", text: rawText };
}
