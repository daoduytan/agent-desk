import { useEffect, useRef, type KeyboardEvent } from "react";
import {
  buildQuestionAnswers,
  formatAnswerSummary,
  isStepAnswered,
  splitRecommendedOption,
  type QuestionStepDraft,
  type QuestionWizardDraft,
} from "../lib/questions";
import {
  permissionSubagentBadgeLabel,
  permissionViewSubagentTarget,
} from "../lib/subagents";
import type {
  AskQuestionAnswer,
  AskQuestionItem,
  PendingPermissionInfo,
} from "../types";

export interface QuestionWizardCardProps {
  perm: PendingPermissionInfo;
  questions: AskQuestionItem[];
  draft?: QuestionWizardDraft;
  busy: boolean;
  onDraftChange: (
    updater: (prev: QuestionWizardDraft) => QuestionWizardDraft
  ) => void;
  onSubmit: (
    permId: string,
    answers: AskQuestionAnswer[],
    reason: string
  ) => void;
  onSkip: (permId: string) => void;
  onOpenSubagent?: (parentSessionId: string, subagentId: string) => void;
  currentSubagentId?: string | null;
}

export function QuestionWizardCard({
  perm,
  questions,
  draft,
  busy,
  onDraftChange,
  onSubmit,
  onSkip,
  onOpenSubagent,
  currentSubagentId,
}: QuestionWizardCardProps) {
  const inputRef = useRef<HTMLInputElement | null>(null);
  const composingRef = useRef(false);

  const total = questions.length;
  const rawStep = draft?.stepIndex ?? 0;
  const stepIndex =
    total > 0 ? Math.min(Math.max(0, rawStep), total - 1) : 0;

  useEffect(() => {
    composingRef.current = false;
  }, [perm.id, stepIndex]);

  if (total === 0) {
    return null;
  }

  const current = questions[stepIndex];
  const stepAns: QuestionStepDraft = draft?.answers?.[stepIndex] ?? {
    selectedOptions: [],
    customText: "",
  };
  const selectedOptions = stepAns.selectedOptions ?? [];
  const selectedSet = new Set(selectedOptions);
  const customText = stepAns.customText ?? "";
  const isLast = stepIndex >= total - 1;
  const canProceed = isStepAnswered(stepAns);

  const handleToggleOption = (opt: string) => {
    if (busy) return;
    onDraftChange((prev) => {
      const prevStep = prev.answers[stepIndex] ?? {
        selectedOptions: [],
        customText: "",
      };
      const prevSelected = prevStep.selectedOptions ?? [];
      let nextSelected: string[];
      if (current.isMultiSelect) {
        if (prevSelected.includes(opt)) {
          nextSelected = prevSelected.filter((item) => item !== opt);
        } else {
          nextSelected = [...prevSelected, opt];
        }
      } else if (prevSelected.includes(opt)) {
        nextSelected = [];
      } else {
        nextSelected = [opt];
      }

      return {
        ...prev,
        answers: {
          ...prev.answers,
          [stepIndex]: {
            ...prevStep,
            selectedOptions: nextSelected,
          },
        },
      };
    });
  };

  const handleCustomTextChange = (value: string) => {
    onDraftChange((prev) => {
      const prevStep = prev.answers[stepIndex] ?? {
        selectedOptions: [],
        customText: "",
      };
      return {
        ...prev,
        answers: {
          ...prev.answers,
          [stepIndex]: {
            ...prevStep,
            customText: value,
          },
        },
      };
    });
  };

  const handleStep = (delta: number) => {
    if (busy) return;
    inputRef.current?.blur();
    onDraftChange((prev) => {
      const cur = Math.min(Math.max(0, prev.stepIndex ?? 0), total - 1);
      const next = Math.min(Math.max(0, cur + delta), total - 1);
      return {
        ...prev,
        stepIndex: next,
      };
    });
  };

  const handleSubmit = () => {
    if (busy || !canProceed) return;
    inputRef.current?.blur();
    const answers = buildQuestionAnswers(questions, draft);
    const reason = formatAnswerSummary(answers);
    onSubmit(perm.id, answers, reason);
  };

  const handleSkip = () => {
    if (busy) return;
    inputRef.current?.blur();
    onSkip(perm.id);
  };

  const handleInputKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key !== "Enter") return;
    if (
      e.nativeEvent.isComposing ||
      e.keyCode === 229 ||
      composingRef.current
    ) {
      return;
    }
    e.preventDefault();
    if (busy || !canProceed) return;
    inputRef.current?.blur();
    if (isLast) {
      handleSubmit();
    } else {
      handleStep(1);
    }
  };

  const toolBadge = perm.toolName.trim();
  const subagentBadge = permissionSubagentBadgeLabel(perm);
  const subagentTarget = permissionViewSubagentTarget(
    perm,
    currentSubagentId
  );

  return (
    <div
      className="permission-card wizard-card"
      role="region"
      aria-label="Hỏi đáp từ Agent"
      data-perm-id={perm.id}
      data-step-index={stepIndex}
    >
      <div className="permission-header wizard-header">
        <div className="wizard-header-left">
          <span className="wizard-step-pill">
            {total > 1 ? `Hỏi đáp · ${stepIndex + 1}/${total}` : "Hỏi đáp"}
          </span>
          {current.isMultiSelect && (
            <span className="wizard-multi-pill">Chọn nhiều</span>
          )}
          {subagentBadge && (
            <span className="permission-subagent-pill">{subagentBadge}</span>
          )}
        </div>
        {toolBadge.length > 0 && (
          <span className="permission-tool">{toolBadge}</span>
        )}
      </div>

      <div className="wizard-question">{current.question}</div>

      {current.options.length > 0 && (
        <div
          className="wizard-options"
          role="group"
          aria-label={current.question}
        >
          {current.options.map((opt, idx) => {
            const isSelected = selectedSet.has(opt);
            const { isRecommended, label } = splitRecommendedOption(opt);
            return (
              <button
                key={`${stepIndex}-${idx}-${opt}`}
                type="button"
                className={`wizard-option-btn ${
                  isSelected ? "wizard-option-btn--selected" : ""
                }`}
                aria-pressed={isSelected}
                disabled={busy}
                onClick={() => handleToggleOption(opt)}
              >
                <span className="wizard-option-main">
                  <span
                    className={`wizard-option-check ${
                      current.isMultiSelect
                        ? "wizard-option-check--multi"
                        : "wizard-option-check--single"
                    } ${isSelected ? "wizard-option-check--selected" : ""}`}
                    aria-hidden="true"
                  >
                    {isSelected ? "✓" : ""}
                  </span>
                  <span className="wizard-option-label">{label}</span>
                </span>
                {isRecommended && (
                  <span className="wizard-rec-pill">Đề xuất</span>
                )}
              </button>
            );
          })}
        </div>
      )}

      <form
        className="wizard-custom-form"
        onSubmit={(e) => e.preventDefault()}
      >
        <input
          ref={inputRef}
          type="text"
          className="text-input wizard-custom-input"
          value={customText}
          disabled={busy}
          onCompositionStart={() => {
            composingRef.current = true;
          }}
          onCompositionEnd={() => {
            composingRef.current = false;
          }}
          onBlur={() => {
            composingRef.current = false;
          }}
          onKeyDown={handleInputKeyDown}
          onChange={(e) => handleCustomTextChange(e.target.value)}
          placeholder="Nhập câu trả lời khác (tùy chọn)..."
          autoComplete="off"
          aria-label="Nhập câu trả lời khác"
        />
      </form>

      <div className="wizard-actions">
        {stepIndex > 0 && (
          <button
            type="button"
            className="btn wizard-btn-back"
            disabled={busy}
            onClick={() => handleStep(-1)}
          >
            Quay lại
          </button>
        )}

        <button
          type="button"
          className="btn btn--primary wizard-btn-next"
          disabled={busy || !canProceed}
          onClick={() => {
            if (isLast) {
              handleSubmit();
            } else {
              handleStep(1);
            }
          }}
        >
          {busy && isLast
            ? "Đang gửi..."
            : isLast
              ? "Gửi câu trả lời"
              : "Tiếp theo"}
        </button>

        <button
          type="button"
          className="btn btn--deny wizard-btn-skip"
          disabled={busy}
          onClick={handleSkip}
        >
          {busy ? "Đang gửi..." : "Bỏ qua"}
        </button>

        {onOpenSubagent && subagentTarget && (
          <button
            type="button"
            className="btn btn--subagent wizard-btn-subagent"
            disabled={busy}
            onClick={() =>
              onOpenSubagent(
                subagentTarget.parentSessionId,
                subagentTarget.subagentId
              )
            }
          >
            Xem subagent
          </button>
        )}
      </div>
    </div>
  );
}
