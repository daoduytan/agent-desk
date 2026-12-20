import type { ChatMessage } from "../types";
import {
  formatToolStepLabel,
  getExpandableToolOutput,
  toolGroupSummaryBadges,
} from "../lib/chatStream";

export function ToolGroup({ steps }: { steps: ChatMessage[] }) {
  if (steps.length === 0) return null;
  const badges = toolGroupSummaryBadges(steps);

  return (
    <details className="tool-group">
      <summary className="tool-group-summary">
        <span className="tool-group-label">
          <span>
            Ran {steps.length} tool {steps.length === 1 ? "step" : "steps"}
          </span>
        </span>
        <span className="tool-group-badges">
          {badges.map(([name, count]) => (
            <span key={name} className="tool-group-badge">
              {name}
              {count > 1 ? ` ×${count}` : ""}
            </span>
          ))}
        </span>
      </summary>
      <div className="tool-group-list">
        {steps.map((step, idx) => {
          const label = formatToolStepLabel(step);
          const shortLabel = label.length > 96 ? `${label.slice(0, 96)}...` : label;
          const output = getExpandableToolOutput(step, label);
          const key = step.id || `${step.stepIndex}-${idx}`;
          if (output) {
            return (
              <div key={key} className="tool-step-item">
                <details className="tool-step-details">
                  <summary className="tool-step-summary" title={label}>
                    {shortLabel}
                  </summary>
                  <pre className="tool-step-output">{output}</pre>
                </details>
              </div>
            );
          }
          return (
            <div key={key} className="tool-step-item" title={label}>
              {shortLabel}
            </div>
          );
        })}
      </div>
    </details>
  );
}
