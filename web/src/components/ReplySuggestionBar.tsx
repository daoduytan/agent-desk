import type { ReplySuggestion } from "../types.ts";

export interface ReplySuggestionBarProps {
  suggestions: ReplySuggestion[];
  disabled?: boolean;
  onSelect: (suggestion: ReplySuggestion) => void;
  onDismiss: () => void;
}

export function ReplySuggestionBar({
  suggestions,
  disabled = false,
  onSelect,
  onDismiss,
}: ReplySuggestionBarProps) {
  if (!suggestions.length) {
    return null;
  }

  return (
    <div
      className="reply-suggestion-bar"
      role="group"
      aria-label="Suggested replies"
      data-testid="reply-suggestion-bar"
    >
      <div className="reply-suggestion-chips">
        {suggestions.map((suggestion) => (
          <button
            key={suggestion.id}
            type="button"
            className="reply-suggestion-chip"
            data-action="send-reply-suggestion"
            data-suggestion-kind={suggestion.kind}
            title={suggestion.text}
            disabled={disabled}
            onClick={() => {
              if (!disabled) {
                onSelect(suggestion);
              }
            }}
          >
            {suggestion.label}
          </button>
        ))}
      </div>
      <button
        type="button"
        className="reply-suggestion-dismiss"
        data-action="dismiss-reply-suggestions"
        aria-label="Dismiss suggestions"
        title="Dismiss suggestions"
        onClick={onDismiss}
      >
        ×
      </button>
    </div>
  );
}
