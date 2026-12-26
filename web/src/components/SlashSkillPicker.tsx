import type { SkillInfo } from "../types";

export interface SlashSkillPickerProps {
  skills: SkillInfo[];
  loading: boolean;
  error: string | null;
  selectedIndex: number;
  query?: string;
  onSelect: (skill: SkillInfo) => void;
}

/**
 * Inline `/` skill autocomplete popover rendered just above the composer card.
 * Shares `.file-mention-picker` styles with `@` mention picker for consistency.
 */
export function SlashSkillPicker({
  skills,
  loading,
  error,
  selectedIndex,
  query,
  onSelect,
}: SlashSkillPickerProps) {
  const showEmpty = !loading && !error && skills.length === 0;

  return (
    <div
      className="file-mention-picker"
      role="listbox"
      aria-label="Chọn skill"
      data-testid="slash-skill-picker"
    >
      <div className="file-mention-picker-head">
        <span className="file-mention-picker-title">/ Skills</span>
        {query !== undefined && query.length > 0 && (
          <span className="file-mention-picker-query" title={query}>
            {query}
          </span>
        )}
      </div>
      <div className="file-mention-picker-list">
        {loading && skills.length === 0 && (
          <div className="file-mention-picker-status">Đang tải danh sách skill…</div>
        )}
        {error && (
          <div className="file-mention-picker-status file-mention-picker-error">
            {error}
          </div>
        )}
        {showEmpty && (
          <div className="file-mention-picker-status">Không tìm thấy skill phù hợp.</div>
        )}
        {skills.map((skill, index) => {
          const selected = index === selectedIndex;
          return (
            <button
              key={skill.name}
              type="button"
              role="option"
              aria-selected={selected}
              className={`file-mention-item${selected ? " file-mention-item--selected" : ""}`}
              data-testid="slash-skill-item"
              onMouseDown={(e) => {
                // Keep textarea focused so click registers reliably on touch/desktop.
                e.preventDefault();
              }}
              onClick={() => onSelect(skill)}
            >
              <span className="file-mention-item-icon slash-skill-badge" aria-hidden="true">
                /
              </span>
              <span className="file-mention-item-main">
                <span className="file-mention-item-name">/{skill.name}</span>
                {skill.description && (
                  <span className="file-mention-item-path">{skill.description}</span>
                )}
              </span>
            </button>
          );
        })}
      </div>
    </div>
  );
}
