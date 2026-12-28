import { extractQuestionsFromPermission, isStepAnswered, type QuestionWizardDraft } from "./questions.ts";
import { parseVoiceCommand } from "./voiceCommands.ts";
import type { VoiceConfirmationKind } from "./voiceSanitizer.ts";
import type { VoiceSettings } from "./voiceSettings.ts";
import type { PendingPermissionInfo } from "../types.ts";

export const MULTI_PERMISSION_VOICE_HINT =
  "Multiple requests are awaiting approval — please tap directly to avoid approving the wrong one.";

export function appendTranscriptToPrompt(current: string, transcript: string): string {
  const spoken = transcript.trim();
  if (!spoken) return current;
  if (!current.trim()) return spoken;
  return /\s$/.test(current) ? `${current}${spoken}` : `${current} ${spoken}`;
}

export interface DispatchVoiceTranscriptOptions {
  transcript: string;
  voiceSettings: VoiceSettings;
  inlinePermissions: PendingPermissionInfo[];
  questionDrafts: Readonly<Record<string, QuestionWizardDraft | undefined>>;
  isSubagentView: boolean;
  runtime: {
    stopSpeaking(): void;
    replayLastAnnouncement(): void;
    speakConfirmation(
      kind: VoiceConfirmationKind,
      detail?: { optionNumber?: number; waitForConfirm?: boolean },
      autoListenAfter?: boolean
    ): void;
    setStatusHint(msg: string): void;
  };
  decidePermission(permissionId: string, allow: boolean): void;
  toggleQuestionOption(permissionId: string, option: string): void;
  setQuestionCustomText(permissionId: string, text: string): void;
  stepQuestion(permissionId: string, delta: number): void;
  submitQuestionAnswers(permissionId: string): void;
  onDictatePrompt?: (text: string, autoSend: boolean) => void;
}

export function dispatchVoiceTranscript({
  transcript,
  voiceSettings,
  inlinePermissions,
  questionDrafts,
  runtime,
  decidePermission,
  toggleQuestionOption,
  setQuestionCustomText,
  stepQuestion,
  submitQuestionAnswers,
  onDictatePrompt,
}: DispatchVoiceTranscriptOptions): void {
  const cleaned = transcript.trim();
  if (!cleaned) return;

  if (!voiceSettings.voiceCommands) {
    if (onDictatePrompt) {
      onDictatePrompt(cleaned, voiceSettings.autoSend);
    } else {
      runtime.setStatusHint("Enable Voice Commands in Voice Settings to approve by voice.");
    }
    return;
  }

  const solePerm = inlinePermissions.length === 1 ? inlinePermissions[0] : null;
  const questionStepIndex = solePerm ? (questionDrafts[solePerm.id]?.stepIndex ?? 0) : 0;
  const cmd = parseVoiceCommand(cleaned, { inlinePermissions, questionStepIndex });

  switch (cmd.type) {
    case "stop_speaking":
      runtime.stopSpeaking();
      return;

    case "replay":
      runtime.replayLastAnnouncement();
      return;

    case "ambiguous_permission":
      runtime.setStatusHint(MULTI_PERMISSION_VOICE_HINT);
      return;

    case "approve_permission":
      decidePermission(cmd.permissionId, true);
      runtime.speakConfirmation("approved", undefined, false);
      return;

    case "deny_permission":
      decidePermission(cmd.permissionId, false);
      runtime.speakConfirmation("denied", undefined, false);
      return;

    case "select_option": {
      const perm = inlinePermissions.find((p) => p.id === cmd.permissionId);
      if (!perm) return;
      const questions = extractQuestionsFromPermission(perm);
      const total = Math.max(1, questions.length);
      const draft = questionDrafts[perm.id];
      const stepIndex = Math.min(Math.max(0, draft?.stepIndex ?? 0), total - 1);
      const currentQ = questions[stepIndex];
      const opt = currentQ?.options?.[cmd.optionIndex];
      if (!currentQ || !opt) return;

      const isLast = stepIndex >= total - 1;
      const stepAns = draft?.answers?.[stepIndex];
      const alreadySelected = Boolean(stepAns?.selectedOptions?.includes(opt));

      if (!currentQ.isMultiSelect && voiceSettings.autoSend) {
        if (!alreadySelected) {
          toggleQuestionOption(perm.id, opt);
        }
        if (isLast) {
          submitQuestionAnswers(perm.id);
          runtime.speakConfirmation(
            "submitted",
            { optionNumber: cmd.optionIndex + 1 },
            false
          );
        } else {
          runtime.speakConfirmation(
            "selected_option",
            { optionNumber: cmd.optionIndex + 1 },
            false
          );
          stepQuestion(perm.id, 1);
        }
      } else {
        toggleQuestionOption(perm.id, opt);
        runtime.speakConfirmation(
          "selected_option",
          { optionNumber: cmd.optionIndex + 1, waitForConfirm: true },
          true
        );
      }
      return;
    }

    case "custom_answer": {
      const perm = inlinePermissions.find((p) => p.id === cmd.permissionId);
      if (!perm) return;
      const questions = extractQuestionsFromPermission(perm);
      const total = Math.max(1, questions.length);
      const draft = questionDrafts[perm.id];
      const stepIndex = Math.min(Math.max(0, draft?.stepIndex ?? 0), total - 1);
      const isLast = stepIndex >= total - 1;

      setQuestionCustomText(perm.id, cmd.text);
      if (voiceSettings.autoSend) {
        if (isLast) {
          submitQuestionAnswers(perm.id);
          runtime.speakConfirmation("submitted", undefined, false);
        } else {
          runtime.speakConfirmation("custom_answer", undefined, false);
          stepQuestion(perm.id, 1);
        }
      } else {
        runtime.speakConfirmation("custom_answer", { waitForConfirm: true }, true);
      }
      return;
    }

    case "submit_question": {
      const perm = inlinePermissions.find((p) => p.id === cmd.permissionId);
      if (!perm) return;
      const questions = extractQuestionsFromPermission(perm);
      const total = Math.max(1, questions.length);
      const draft = questionDrafts[perm.id];
      const stepIndex = Math.min(Math.max(0, draft?.stepIndex ?? 0), total - 1);
      const stepAns = draft?.answers?.[stepIndex];

      if (!isStepAnswered(stepAns)) {
        runtime.setStatusHint("Please select an option or speak an answer before sending.");
        return;
      }

      const isLast = stepIndex >= total - 1;
      if (isLast) {
        submitQuestionAnswers(perm.id);
        runtime.speakConfirmation("submitted", undefined, false);
      } else {
        stepQuestion(perm.id, 1);
      }
      return;
    }

    case "dictate_prompt":
      if (onDictatePrompt) {
        onDictatePrompt(cmd.text, voiceSettings.autoSend);
      } else {
        runtime.setStatusHint("Say approve, skip, or tap the button directly on screen.");
      }
      return;
  }
}
