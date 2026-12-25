import assert from "node:assert/strict";
import test from "node:test";
import {
  replySuggestionMessageKey,
  shouldShowReplySuggestions,
  type ReplySuggestionVisibilityInput,
} from "../src/lib/replySuggestions.ts";
import type { ChatMessage, ReplySuggestionResult } from "../src/types.ts";

const SAMPLE_RESULT: ReplySuggestionResult = {
  language: "en",
  category: "yes_no",
  suggestions: [
    { id: "confirm-yes", label: "Yes", text: "Yes", kind: "confirm" },
    { id: "confirm-no", label: "No", text: "No", kind: "confirm" },
  ],
};

function makeBaseInput(
  overrides: Partial<ReplySuggestionVisibilityInput> = {}
): ReplySuggestionVisibilityInput {
  return {
    canSendPrompt: true,
    sessionStatus: "idle",
    waitingSubagents: false,
    pendingPermissionCount: 0,
    workflowLocked: false,
    hasWaitingWorkflowCheckpoint: false,
    sending: false,
    draft: "",
    hasAttachedWorkflow: false,
    readyAttachmentCount: 0,
    voiceListening: false,
    messageKey: "s1:m1:3",
    dismissedMessageKey: "",
    result: SAMPLE_RESULT,
    ...overrides,
  };
}

test("replySuggestionMessageKey formats session:id:stepIndex", () => {
  const msg = { id: "m9", stepIndex: 12 } as ChatMessage;
  assert.equal(replySuggestionMessageKey("s1", msg), "s1:m9:12");
  assert.equal(replySuggestionMessageKey("s1", undefined), "");
  assert.equal(replySuggestionMessageKey("", msg), "");
});

test("shouldShowReplySuggestions allows clean idle state and enforces all guards", () => {
  assert.equal(shouldShowReplySuggestions(makeBaseInput()), true);
  assert.equal(
    shouldShowReplySuggestions(makeBaseInput({ sessionStatus: "running" })),
    false
  );
  assert.equal(
    shouldShowReplySuggestions(makeBaseInput({ waitingSubagents: true })),
    false
  );
  assert.equal(
    shouldShowReplySuggestions(makeBaseInput({ pendingPermissionCount: 1 })),
    false
  );
  assert.equal(
    shouldShowReplySuggestions(makeBaseInput({ workflowLocked: true })),
    false
  );
  assert.equal(
    shouldShowReplySuggestions(
      makeBaseInput({ hasWaitingWorkflowCheckpoint: true })
    ),
    false
  );
  assert.equal(
    shouldShowReplySuggestions(makeBaseInput({ sending: true })),
    false
  );
  assert.equal(
    shouldShowReplySuggestions(makeBaseInput({ draft: "hello" })),
    false
  );
  assert.equal(
    shouldShowReplySuggestions(makeBaseInput({ hasAttachedWorkflow: true })),
    false
  );
  assert.equal(
    shouldShowReplySuggestions(makeBaseInput({ readyAttachmentCount: 1 })),
    false
  );
  assert.equal(
    shouldShowReplySuggestions(makeBaseInput({ voiceListening: true })),
    false
  );
  assert.equal(
    shouldShowReplySuggestions(makeBaseInput({ pickerOpen: true })),
    false
  );
  assert.equal(
    shouldShowReplySuggestions(
      makeBaseInput({ dismissedMessageKey: "s1:m1:3" })
    ),
    false
  );
  assert.equal(
    shouldShowReplySuggestions(
      makeBaseInput({ dismissedMessageKey: "s1:m0:2" })
    ),
    true
  );
  assert.equal(
    shouldShowReplySuggestions(makeBaseInput({ result: null })),
    false
  );
});
