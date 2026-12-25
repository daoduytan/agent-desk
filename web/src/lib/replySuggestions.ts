import type { ChatMessage, ReplySuggestionResult } from "../types.ts";

export interface ReplySuggestionVisibilityInput {
  canSendPrompt: boolean;
  sessionStatus: string;
  waitingSubagents?: boolean;
  pendingPermissionCount: number;
  workflowLocked: boolean;
  hasWaitingWorkflowCheckpoint: boolean;
  sending: boolean;
  draft: string;
  hasAttachedWorkflow: boolean;
  readyAttachmentCount: number;
  voiceListening: boolean;
  pickerOpen?: boolean;
  messageKey: string;
  dismissedMessageKey: string;
  result: ReplySuggestionResult | null;
}

export function replySuggestionMessageKey(
  sessionId: string,
  lastMessage: ChatMessage | undefined
): string {
  if (!sessionId || !lastMessage) {
    return "";
  }
  return `${sessionId}:${lastMessage.id}:${lastMessage.stepIndex}`;
}

export function shouldShowReplySuggestions(
  input: ReplySuggestionVisibilityInput
): boolean {
  return Boolean(
    input.canSendPrompt &&
      input.sessionStatus === "idle" &&
      !input.waitingSubagents &&
      input.pendingPermissionCount === 0 &&
      !input.workflowLocked &&
      !input.hasWaitingWorkflowCheckpoint &&
      !input.sending &&
      !input.draft.trim() &&
      !input.hasAttachedWorkflow &&
      input.readyAttachmentCount === 0 &&
      !input.voiceListening &&
      !input.pickerOpen &&
      input.messageKey &&
      input.dismissedMessageKey !== input.messageKey &&
      input.result &&
      input.result.suggestions.length > 0
  );
}
