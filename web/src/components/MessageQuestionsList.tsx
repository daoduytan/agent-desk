import type { AskQuestionItem } from "../types";
import { splitRecommendedOption } from "../lib/questions";

export function MessageQuestionsList({
  questions,
}: {
  questions: readonly AskQuestionItem[];
}) {
  if (questions.length === 0) return null;

  return (
    <div className="msg-questions-list">
      {questions.map((q, idx) => (
        <div key={idx} className="msg-question-item">
          <div className="msg-question-title">
            {questions.length > 1 ? (
              <span className="msg-question-num">Question {idx + 1}</span>
            ) : null}
            <span>{q.question}</span>
            {q.isMultiSelect ? (
              <span className="perm-multi-pill">Multi-select</span>
            ) : null}
          </div>
          {q.options && q.options.length > 0 ? (
            <ul className="msg-question-options">
              {q.options.map((opt, optIdx) => {
                const { label, isRecommended } = splitRecommendedOption(opt);
                return (
                  <li key={optIdx} className="msg-question-opt">
                    <span>{label}</span>
                    {isRecommended ? (
                      <span className="option-rec-badge">Recommended</span>
                    ) : null}
                  </li>
                );
              })}
            </ul>
          ) : null}
        </div>
      ))}
    </div>
  );
}
