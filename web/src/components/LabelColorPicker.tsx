import {
  getLabelColorClass,
  LABEL_COLOR_NAMES,
  LABEL_COLORS,
  type LabelColor,
} from "../types";

interface LabelColorPickerProps {
  value: LabelColor | null;
  allowAuto?: boolean;
  disabled?: boolean;
  onChange: (color: LabelColor | null) => void;
}

export function LabelColorPicker({
  value,
  allowAuto = true,
  disabled = false,
  onChange,
}: LabelColorPickerProps) {
  return (
    <div
      className="color-picker-row"
      role="group"
      aria-label="Choose label color"
    >
      {allowAuto && (
        <button
          type="button"
          className={`color-auto-btn ${
            value === null ? "color-auto-btn--active" : ""
          }`}
          disabled={disabled}
          aria-pressed={value === null}
          onClick={() => onChange(null)}
        >
          Auto
        </button>
      )}
      {LABEL_COLORS.map((color) => {
        const picked = value === color;
        return (
          <button
            key={color}
            type="button"
            className={`color-swatch-btn ${getLabelColorClass(color)} ${
              picked ? "color-swatch-btn--active" : ""
            }`}
            aria-label={`Color ${LABEL_COLOR_NAMES[color]}`}
            aria-pressed={picked}
            disabled={disabled}
            onClick={() => onChange(color)}
          >
            <span className="color-swatch-circle">{picked ? "✓" : ""}</span>
          </button>
        );
      })}
    </div>
  );
}
